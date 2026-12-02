//! Rigel-owned cookie store. Implements reqwest's `CookieStore` so the
//! engine and the cookie manager share one enumerable, editable jar.
//! Pure logic, unit tested; times are unix seconds passed in by callers.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::header::HeaderValue;

use crate::panels::history::model::civil_from_days;

/// `SameSite` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SameSite {
    /// Attribute absent.
    #[default]
    Unspecified,
    /// `SameSite=None`.
    None,
    /// `SameSite=Lax`.
    Lax,
    /// `SameSite=Strict`.
    Strict,
}

impl SameSite {
    /// Label shown in the UI.
    pub fn label(self) -> &'static str {
        match self {
            SameSite::Unspecified => "unset",
            SameSite::None => "None",
            SameSite::Lax => "Lax",
            SameSite::Strict => "Strict",
        }
    }

    /// Next value in the cycle (UI toggle).
    pub fn next(self) -> Self {
        match self {
            SameSite::Unspecified => SameSite::Lax,
            SameSite::Lax => SameSite::Strict,
            SameSite::Strict => SameSite::None,
            SameSite::None => SameSite::Unspecified,
        }
    }
}

/// One stored cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Lowercase domain without a leading dot.
    pub domain: String,
    /// Sent only to exactly `domain` (no `Domain` attribute was given).
    pub host_only: bool,
    /// Path scope, starting with `/`.
    pub path: String,
    /// Expiry as unix seconds; `None` is a session cookie.
    pub expires: Option<i64>,
    /// `Secure` attribute.
    pub secure: bool,
    /// `HttpOnly` attribute.
    pub http_only: bool,
    /// `SameSite` attribute.
    pub same_site: SameSite,
}

impl Cookie {
    /// A blank session cookie for `domain`.
    pub fn new(name: &str, value: &str, domain: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: value.to_owned(),
            domain: normalize_domain(domain),
            host_only: false,
            path: "/".into(),
            expires: None,
            secure: false,
            http_only: false,
            same_site: SameSite::Unspecified,
        }
    }

    fn same_key(&self, o: &Cookie) -> bool {
        self.name == o.name && self.domain == o.domain && self.path == o.path
    }

    /// True when `now` is at or past the expiry.
    pub fn expired(&self, now: i64) -> bool {
        self.expires.is_some_and(|e| e <= now)
    }

    fn matches(&self, host: &str, path: &str, https: bool) -> bool {
        domain_match(host, &self.domain, self.host_only)
            && path_match(path, &self.path)
            && (!self.secure || https)
    }
}

fn normalize_domain(d: &str) -> String {
    d.trim().trim_start_matches('.').to_ascii_lowercase()
}

fn domain_match(host: &str, domain: &str, host_only: bool) -> bool {
    host == domain
        || (!host_only
            && host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

fn path_match(req: &str, cookie: &str) -> bool {
    req == cookie
        || (req.starts_with(cookie)
            && (cookie.ends_with('/') || req.as_bytes().get(cookie.len()) == Some(&b'/')))
}

fn default_path(url_path: &str) -> String {
    match url_path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => url_path[..i].to_owned(),
    }
}

/// Days since the epoch for a civil date (inverse of `civil_from_days`).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse an HTTP date (`Sun, 06 Nov 1994 08:49:37 GMT` and the RFC 850 form).
pub fn parse_http_date(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (mut day, mut month, mut year, mut time) = (None, None, None, None);
    for tok in s.split([' ', '-', ',']).filter(|t| !t.is_empty()) {
        if time.is_none() && tok.contains(':') {
            let mut it = tok.split(':').map(|x| x.parse::<i64>().ok());
            time = Some((it.next()??, it.next()??, it.next().flatten().unwrap_or(0)));
        } else if let Ok(n) = tok.parse::<i64>() {
            if day.is_none() && tok.len() <= 2 {
                day = Some(n as u32);
            } else if year.is_none() {
                year = Some(if tok.len() <= 2 {
                    if n < 70 { 2000 + n } else { 1900 + n }
                } else {
                    n
                });
            }
        } else if month.is_none()
            && let Some(i) = MONTHS
                .iter()
                .position(|m| tok.get(..3).is_some_and(|t| t.eq_ignore_ascii_case(m)))
        {
            month = Some(i as u32 + 1);
        }
    }
    let (h, mi, sec) = time?;
    let (d, mo, y) = (day?, month?, year?);
    if !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec)
}

/// `YYYY-MM-DD HH:MM:SS` (UTC) for the editor; empty for a session cookie.
pub fn format_expires(e: Option<i64>) -> String {
    match e {
        None => String::new(),
        Some(t) => {
            let (y, m, d) = civil_from_days(t.div_euclid(86_400));
            let r = t.rem_euclid(86_400);
            format!(
                "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
                r / 3600,
                r / 60 % 60,
                r % 60
            )
        }
    }
}

/// Parse the editor's expiry text: empty is a session cookie, otherwise
/// `YYYY-MM-DD[ HH:MM[:SS]]` (UTC) or unix seconds.
pub fn parse_expires(s: &str) -> Result<Option<i64>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if let Ok(n) = s.parse::<i64>()
        && s.len() > 8
    {
        return Ok(Some(n));
    }
    let bad = || format!("expires {s:?}: use YYYY-MM-DD HH:MM:SS (UTC)");
    let (date, time) = s.split_once([' ', 'T']).unwrap_or((s, "00:00:00"));
    let mut dp = date.split('-').map(|x| x.parse::<i64>().ok());
    let y = dp.next().flatten().ok_or_else(bad)?;
    let m = dp.next().flatten().ok_or_else(bad)?;
    let d = dp.next().flatten().ok_or_else(bad)?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    let mut tp = time
        .trim_end_matches('Z')
        .split(':')
        .map(|x| x.parse::<i64>().ok());
    let h = tp.next().flatten().ok_or_else(bad)?;
    let mi = tp.next().flatten().unwrap_or(0);
    let sec = tp.next().flatten().unwrap_or(0);
    if h > 23 || mi > 59 || sec > 59 {
        return Err(bad());
    }
    Ok(Some(
        days_from_civil(y, m as u32, d as u32) * 86_400 + h * 3600 + mi * 60 + sec,
    ))
}

/// Parse one `Set-Cookie` header received from `host` at `url_path`.
pub fn parse_set_cookie(header: &str, host: &str, url_path: &str, now: i64) -> Option<Cookie> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let mut c = Cookie::new(name, value.trim(), host);
    c.host_only = true;
    c.path = default_path(url_path);
    let mut max_age = None;
    for attr in parts {
        let (k, v) = attr.split_once('=').unwrap_or((attr, ""));
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "domain" if !v.is_empty() => {
                let d = normalize_domain(v);
                // Reject domains the sending host does not belong to.
                if !domain_match(host, &d, false) {
                    return None;
                }
                c.domain = d;
                c.host_only = false;
            }
            "path" if v.starts_with('/') => c.path = v.to_owned(),
            "expires" => c.expires = parse_http_date(v),
            "max-age" => max_age = v.parse::<i64>().ok(),
            "secure" => c.secure = true,
            "httponly" => c.http_only = true,
            "samesite" => {
                c.same_site = match v.to_ascii_lowercase().as_str() {
                    "lax" => SameSite::Lax,
                    "strict" => SameSite::Strict,
                    "none" => SameSite::None,
                    _ => SameSite::Unspecified,
                }
            }
            _ => {}
        }
    }
    if let Some(m) = max_age {
        c.expires = Some(now.saturating_add(m));
    }
    Some(c)
}

/// The shared, enumerable cookie jar.
#[derive(Default)]
pub struct CookieJar {
    cookies: Mutex<Vec<Cookie>>,
}

impl CookieJar {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Cookie>> {
        self.cookies.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Insert or replace (same name, domain, path). An already-expired
    /// cookie deletes the existing one instead.
    pub fn upsert(&self, c: Cookie, now: i64) {
        let mut all = self.lock();
        let at = all.iter().position(|x| x.same_key(&c));
        if c.expired(now) {
            if let Some(i) = at {
                all.remove(i);
            }
        } else if let Some(i) = at {
            all[i] = c;
        } else {
            all.push(c);
        }
    }

    /// Replace the cookie identified by `old` with `new` (key may change).
    pub fn replace(&self, old: &Cookie, new: Cookie, now: i64) {
        self.remove(old);
        self.upsert(new, now);
    }

    /// Delete one cookie.
    pub fn remove(&self, c: &Cookie) {
        self.lock().retain(|x| !x.same_key(c));
    }

    /// Delete every cookie of `domain`.
    pub fn clear_domain(&self, domain: &str) {
        self.lock().retain(|x| x.domain != domain);
    }

    /// Delete everything.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Drop expired cookies.
    pub fn purge_expired(&self, now: i64) {
        self.lock().retain(|c| !c.expired(now));
    }

    /// All live cookies sorted by domain, path, name.
    pub fn list(&self, now: i64) -> Vec<Cookie> {
        let mut v: Vec<Cookie> = self
            .lock()
            .iter()
            .filter(|c| !c.expired(now))
            .cloned()
            .collect();
        v.sort_by(|a, b| (&a.domain, &a.path, &a.name).cmp(&(&b.domain, &b.path, &b.name)));
        v
    }

    /// Store a `Set-Cookie` header received from `url`.
    pub fn set_from_header(&self, header: &str, url: &url::Url, now: i64) {
        if let Some(host) = url.host_str()
            && let Some(c) = parse_set_cookie(header, &host.to_ascii_lowercase(), url.path(), now)
        {
            self.upsert(c, now);
        }
    }

    /// The `Cookie` header value for a request to `url`, longest paths first.
    pub fn header_for(&self, url: &url::Url, now: i64) -> Option<String> {
        let host = url.host_str()?.to_ascii_lowercase();
        let https = url.scheme() == "https";
        let all = self.lock();
        let mut hit: Vec<&Cookie> = all
            .iter()
            .filter(|c| !c.expired(now) && c.matches(&host, url.path(), https))
            .collect();
        if hit.is_empty() {
            return None;
        }
        hit.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        Some(
            hit.iter()
                .map(|c| format!("{}={}", c.name, c.value))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

/// Current unix time in seconds.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl reqwest::cookie::CookieStore for CookieJar {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &HeaderValue>, url: &url::Url) {
        let t = now();
        for h in headers {
            if let Ok(s) = h.to_str() {
                self.set_from_header(s, url, t);
            }
        }
    }

    fn cookies(&self, url: &url::Url) -> Option<HeaderValue> {
        HeaderValue::from_str(&self.header_for(url, now())?).ok()
    }
}

/// The app-wide jar. Pass `shared().clone()` to the HTTP client builder.
pub fn shared() -> &'static Arc<CookieJar> {
    static JAR: OnceLock<Arc<CookieJar>> = OnceLock::new();
    JAR.get_or_init(Default::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> url::Url {
        url::Url::parse(s).unwrap()
    }

    #[test]
    fn set_list_and_send() {
        let j = CookieJar::default();
        let url = u("https://api.example.com/v1/users");
        j.set_from_header(
            "sid=abc; Path=/; Domain=example.com; HttpOnly; Secure; SameSite=Lax",
            &url,
            100,
        );
        j.set_from_header("theme=dark", &url, 100);
        let l = j.list(100);
        assert_eq!(l.len(), 2);
        let sid = l.iter().find(|c| c.name == "sid").unwrap();
        assert_eq!(sid.domain, "example.com");
        assert!(sid.secure && sid.http_only && !sid.host_only);
        assert_eq!(sid.same_site, SameSite::Lax);
        let theme = l.iter().find(|c| c.name == "theme").unwrap();
        assert!(theme.host_only);
        assert_eq!(theme.path, "/v1");
        assert_eq!(
            j.header_for(&u("https://other.example.com/"), 100)
                .as_deref(),
            Some("sid=abc")
        );
        assert_eq!(j.header_for(&u("http://other.example.com/"), 100), None);
        assert_eq!(
            j.header_for(&u("https://api.example.com/v1/x"), 100)
                .as_deref(),
            Some("theme=dark; sid=abc")
        );
    }

    #[test]
    fn edit_and_replace() {
        let j = CookieJar::default();
        let mut c = Cookie::new("a", "1", ".Example.com");
        j.upsert(c.clone(), 0);
        let old = c.clone();
        c.value = "2".into();
        c.name = "b".into();
        j.replace(&old, c, 0);
        let l = j.list(0);
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].name.as_str(), l[0].value.as_str()), ("b", "2"));
        assert_eq!(l[0].domain, "example.com");
    }

    #[test]
    fn expiry_and_delete() {
        let j = CookieJar::default();
        let url = u("http://x.test/");
        j.set_from_header("a=1; Max-Age=60", &url, 1000);
        assert_eq!(j.list(1059).len(), 1);
        assert_eq!(j.list(1060).len(), 0);
        assert_eq!(j.header_for(&url, 1060), None);
        j.set_from_header("a=1; Max-Age=0", &url, 1000);
        assert_eq!(j.lock().len(), 0);
        j.set_from_header("a=1; Max-Age=5", &url, 0);
        j.purge_expired(10);
        assert_eq!(j.lock().len(), 0);
    }

    #[test]
    fn clear_domain_and_all() {
        let j = CookieJar::default();
        j.upsert(Cookie::new("a", "1", "a.test"), 0);
        j.upsert(Cookie::new("b", "1", "b.test"), 0);
        j.clear_domain("a.test");
        assert_eq!(j.list(0).len(), 1);
        j.clear();
        assert!(j.list(0).is_empty());
    }

    #[test]
    fn rejects_foreign_domain() {
        let j = CookieJar::default();
        j.set_from_header("a=1; Domain=evil.com", &u("https://good.com/"), 0);
        assert!(j.list(0).is_empty());
    }

    #[test]
    fn dates() {
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(parse_http_date("garbage"), None);
        let t = parse_expires("2030-01-02 03:04:05").unwrap();
        assert_eq!(format_expires(t), "2030-01-02 03:04:05");
        assert_eq!(parse_expires("").unwrap(), None);
        assert!(parse_expires("2030-13-01").is_err());
    }

    #[test]
    fn path_rules() {
        assert!(path_match("/a/b", "/a"));
        assert!(!path_match("/ab", "/a"));
        assert!(path_match("/", "/"));
    }
}
