//! Header name and value suggestions, presets and the matching rules. Pure
//! data and functions so the tests pin them down; the Headers panel renders
//! the results.

use rigel_model::KeyValue;

/// Common HTTP header names (IANA message-header registry plus the usual
/// de-facto `X-` ones), the list suggestions are drawn from.
pub const HEADER_NAMES: &[&str] = &[
    "Accept",
    "Accept-Charset",
    "Accept-Datetime",
    "Accept-Encoding",
    "Accept-Language",
    "Accept-Patch",
    "Accept-Ranges",
    "Access-Control-Allow-Credentials",
    "Access-Control-Allow-Headers",
    "Access-Control-Allow-Methods",
    "Access-Control-Allow-Origin",
    "Access-Control-Expose-Headers",
    "Access-Control-Max-Age",
    "Access-Control-Request-Headers",
    "Access-Control-Request-Method",
    "Age",
    "Allow",
    "Alt-Svc",
    "Authorization",
    "Cache-Control",
    "Clear-Site-Data",
    "Connection",
    "Content-Disposition",
    "Content-Encoding",
    "Content-Language",
    "Content-Length",
    "Content-Location",
    "Content-MD5",
    "Content-Range",
    "Content-Security-Policy",
    "Content-Type",
    "Cookie",
    "Cross-Origin-Embedder-Policy",
    "Cross-Origin-Opener-Policy",
    "Cross-Origin-Resource-Policy",
    "DNT",
    "Date",
    "ETag",
    "Expect",
    "Expires",
    "Forwarded",
    "From",
    "Host",
    "If-Match",
    "If-Modified-Since",
    "If-None-Match",
    "If-Range",
    "If-Unmodified-Since",
    "Keep-Alive",
    "Last-Modified",
    "Link",
    "Location",
    "Max-Forwards",
    "Origin",
    "Pragma",
    "Prefer",
    "Proxy-Authenticate",
    "Proxy-Authorization",
    "Range",
    "Referer",
    "Referrer-Policy",
    "Retry-After",
    "Sec-Fetch-Dest",
    "Sec-Fetch-Mode",
    "Sec-Fetch-Site",
    "Sec-WebSocket-Protocol",
    "Server",
    "Server-Timing",
    "Set-Cookie",
    "SourceMap",
    "Strict-Transport-Security",
    "TE",
    "Timing-Allow-Origin",
    "Trailer",
    "Transfer-Encoding",
    "Upgrade",
    "Upgrade-Insecure-Requests",
    "User-Agent",
    "Vary",
    "Via",
    "WWW-Authenticate",
    "X-API-Key",
    "X-Correlation-ID",
    "X-CSRF-Token",
    "X-Content-Type-Options",
    "X-Forwarded-For",
    "X-Forwarded-Host",
    "X-Forwarded-Proto",
    "X-Frame-Options",
    "X-HTTP-Method-Override",
    "X-Request-ID",
    "X-Requested-With",
    "X-XSS-Protection",
];

const CONTENT_TYPES: &[&str] = &[
    "application/json",
    "application/x-www-form-urlencoded",
    "multipart/form-data",
    "application/xml",
    "text/plain",
    "text/html",
    "text/csv",
    "application/octet-stream",
    "application/graphql",
    "application/problem+json",
    "application/merge-patch+json",
    "application/ld+json",
];

const ACCEPT: &[&str] = &[
    "application/json",
    "*/*",
    "text/html",
    "application/xml",
    "text/plain",
    "text/event-stream",
    "application/problem+json",
    "application/json, text/plain, */*",
];

const AUTHORIZATION: &[&str] = &[
    "Bearer ",
    "Basic ",
    "Digest ",
    "Token ",
    "AWS4-HMAC-SHA256 ",
];

const CACHE_CONTROL: &[&str] = &[
    "no-cache",
    "no-store",
    "max-age=0",
    "max-age=3600",
    "must-revalidate",
    "public",
    "private",
    "no-transform",
];

const ENCODING: &[&str] = &[
    "gzip, deflate, br, zstd",
    "gzip",
    "br",
    "identity",
    "deflate",
];
const LANGUAGE: &[&str] = &["en-US", "en-US,en;q=0.9", "en", "de", "fr", "es", "*"];
const CONNECTION: &[&str] = &["keep-alive", "close", "upgrade"];
const CHARSET: &[&str] = &["utf-8", "iso-8859-1", "*"];
const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "HEAD"];
const XFO: &[&str] = &["DENY", "SAMEORIGIN"];
const NOSNIFF: &[&str] = &["nosniff"];
const REQUESTED_WITH: &[&str] = &["XMLHttpRequest"];
const PREFER: &[&str] = &["return=minimal", "return=representation", "respond-async"];
const EXPECT: &[&str] = &["100-continue"];
const RANGE: &[&str] = &["bytes=0-1023", "bytes=0-"];
const PROTO: &[&str] = &["https", "http"];
const UPGRADE: &[&str] = &["websocket", "h2c"];
const TE: &[&str] = &["trailers"];
const REFERRER: &[&str] = &[
    "no-referrer",
    "same-origin",
    "strict-origin-when-cross-origin",
];
const HSTS: &[&str] = &["max-age=31536000; includeSubDomains"];
const DNT: &[&str] = &["1", "0"];
const NO_CACHE: &[&str] = &["no-cache"];

/// Value suggestions for a header name (case-insensitive); empty when none.
pub fn values_for(name: &str) -> &'static [&'static str] {
    match name.trim().to_ascii_lowercase().as_str() {
        "content-type" => CONTENT_TYPES,
        "accept" => ACCEPT,
        "authorization" | "proxy-authorization" => AUTHORIZATION,
        "cache-control" => CACHE_CONTROL,
        "pragma" => NO_CACHE,
        "accept-encoding" | "content-encoding" => ENCODING,
        "accept-language" | "content-language" => LANGUAGE,
        "connection" => CONNECTION,
        "accept-charset" => CHARSET,
        "access-control-request-method"
        | "access-control-allow-methods"
        | "x-http-method-override" => METHODS,
        "x-frame-options" => XFO,
        "x-content-type-options" => NOSNIFF,
        "x-requested-with" => REQUESTED_WITH,
        "prefer" => PREFER,
        "expect" => EXPECT,
        "range" => RANGE,
        "x-forwarded-proto" => PROTO,
        "upgrade" => UPGRADE,
        "te" => TE,
        "referrer-policy" => REFERRER,
        "strict-transport-security" => HSTS,
        "dnt" => DNT,
        _ => &[],
    }
}

/// Entries of `list` matching what the user typed: prefix matches first, then
/// substring matches. An exact (case-insensitive) match yields nothing, since
/// there is nothing left to complete.
pub fn filter(typed: &str, list: &'static [&'static str], limit: usize) -> Vec<&'static str> {
    let q = typed.trim().to_ascii_lowercase();
    let mut prefix = Vec::new();
    let mut inner = Vec::new();
    for &c in list {
        let lc = c.to_ascii_lowercase();
        if lc == q {
            return Vec::new();
        }
        if q.is_empty() || lc.starts_with(&q) {
            prefix.push(c);
        } else if lc.contains(&q) {
            inner.push(c);
        }
    }
    prefix.extend(inner);
    prefix.truncate(limit);
    prefix
}

/// Name suggestions for `typed`.
pub fn name_suggestions(typed: &str, limit: usize) -> Vec<&'static str> {
    filter(typed, HEADER_NAMES, limit)
}

/// Value suggestions for header `name` given the `typed` value so far.
pub fn value_suggestions(name: &str, typed: &str, limit: usize) -> Vec<&'static str> {
    filter(typed, values_for(name), limit)
}

/// A named set of headers the Presets menu adds in one click.
pub struct Preset {
    /// Menu label.
    pub name: &'static str,
    /// Headers it sets.
    pub headers: &'static [(&'static str, &'static str)],
}

/// The built-in presets.
pub const PRESETS: &[Preset] = &[
    Preset {
        name: "JSON API",
        headers: &[
            ("Accept", "application/json"),
            ("Content-Type", "application/json"),
        ],
    },
    Preset {
        name: "Form",
        headers: &[
            ("Accept", "*/*"),
            ("Content-Type", "application/x-www-form-urlencoded"),
        ],
    },
    Preset {
        name: "No cache",
        headers: &[("Cache-Control", "no-cache"), ("Pragma", "no-cache")],
    },
];

/// `existing` with the preset's headers set: an existing header of the same
/// name (case-insensitive) gets the preset value and is enabled, others append.
pub fn apply_preset(existing: &[KeyValue], preset: &Preset) -> Vec<KeyValue> {
    let mut out = existing.to_vec();
    for (k, v) in preset.headers {
        match out.iter_mut().find(|h| h.key.eq_ignore_ascii_case(k)) {
            Some(h) => {
                h.value = (*v).to_owned();
                h.enabled = true;
            }
            None => out.push(KeyValue::new(*k, *v)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_matches_rank_before_substring() {
        let r = name_suggestions("con", 10);
        assert_eq!(r[0], "Connection");
        assert!(r.contains(&"Content-Type"));
        let r = name_suggestions("type", 10);
        assert!(r.contains(&"Content-Type"));
    }

    #[test]
    fn exact_match_offers_nothing_and_empty_lists_all() {
        assert!(name_suggestions("content-type", 10).is_empty());
        assert_eq!(name_suggestions("", 5).len(), 5);
    }

    #[test]
    fn values_follow_the_header() {
        assert!(value_suggestions("content-type", "", 20).contains(&"application/json"));
        assert_eq!(value_suggestions("Authorization", "", 10)[0], "Bearer ");
        assert!(value_suggestions("Cache-Control", "no-", 10).contains(&"no-store"));
        assert!(value_suggestions("X-Unknown", "", 10).is_empty());
    }

    #[test]
    fn list_has_no_duplicates_and_covers_the_basics() {
        let mut seen = std::collections::HashSet::new();
        for n in HEADER_NAMES {
            assert!(seen.insert(n.to_ascii_lowercase()), "duplicate {n}");
        }
        for n in [
            "Accept",
            "Authorization",
            "Content-Type",
            "Cache-Control",
            "User-Agent",
            "Cookie",
        ] {
            assert!(HEADER_NAMES.contains(&n));
        }
    }

    #[test]
    fn preset_sets_without_duplicating() {
        let existing = vec![KeyValue {
            key: "accept".into(),
            value: "text/html".into(),
            enabled: false,
            description: None,
        }];
        let out = apply_preset(&existing, &PRESETS[0]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].value, "application/json");
        assert!(out[0].enabled);
        assert_eq!(out[1].key, "Content-Type");
        // Applying twice changes nothing.
        assert_eq!(apply_preset(&out, &PRESETS[0]), out);
    }
}
