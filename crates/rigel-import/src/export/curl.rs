//! Export to cURL commands: one `curl` per request in a single shell file.
//!
//! Each command is preceded by a comment naming its folder and request. The
//! text re-imports through [`crate::curl::CurlImporter`]. `{{variables}}`
//! stay as written unless an environment is given to resolve them against;
//! then dynamic variables (`{{$guid}}`) get one generated value each.

use std::collections::HashMap;

use rigel_model::{
    ApiKeyLocation, Auth, Body, Collection, Environment, Folder, Item, Request, RequestKind,
};

use super::postman::Exported;

/// Serialize `c` as shell `curl` commands; `{{vars}}` are left as written.
pub fn curl(c: &Collection) -> String {
    curl_with_warnings(c, None).text
}

/// Like [`curl`], resolving `{{vars}}` from `env` (over the collection's own
/// variables) when given, and returning warnings for anything dropped.
///
/// Secret variables are never resolved: they stay as `{{name}}`.
pub fn curl_with_warnings(c: &Collection, env: Option<&Environment>) -> Exported {
    let mut cx = Cx::default();
    if let Some(env) = env {
        for v in c.meta.variables.iter().chain(env.variables.iter()) {
            if !v.enabled {
                cx.vars.remove(&v.key);
                cx.secrets.remove(&v.key);
            } else if v.secret {
                cx.vars.remove(&v.key);
                cx.secrets.insert(v.key.clone());
            } else {
                cx.secrets.remove(&v.key);
                cx.vars.insert(v.key.clone(), v.value.clone());
            }
        }
        cx.resolve = true;
    }
    let mut out = format!("#!/bin/sh\n# {}\n", c.meta.name.replace('\n', " "));
    if let Some(env) = env {
        out.push_str(&format!(
            "# variables resolved against environment \"{}\"\n",
            env.name.replace('\n', " ")
        ));
    }
    out.push('\n');
    cx.items(&c.root, &mut Vec::new(), &mut out);
    for s in std::mem::take(&mut cx.unresolved_secrets) {
        cx.warnings.push(format!(
            "secret variable \"{s}\" was left as {{{{{s}}}}} (export it in your shell or substitute it yourself)"
        ));
    }
    Exported {
        text: out,
        warnings: cx.warnings,
    }
}

#[derive(Default)]
struct Cx {
    resolve: bool,
    vars: HashMap<String, String>,
    secrets: std::collections::BTreeSet<String>,
    unresolved_secrets: std::collections::BTreeSet<String>,
    warnings: Vec<String>,
}

/// Single-quote `s` for a POSIX shell.
fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

impl Cx {
    fn warn(&mut self, w: String) {
        if !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }

    fn sub(&mut self, input: &str) -> String {
        if !self.resolve || !input.contains("{{") {
            return input.to_owned();
        }
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(i) = rest.find("{{") {
            out.push_str(&rest[..i]);
            let tail = &rest[i..];
            let Some(end) = tail.find("}}") else {
                out.push_str(tail);
                return out;
            };
            let name = tail[2..end].trim();
            if let Some(v) = self.vars.get(name) {
                out.push_str(v);
            } else if let Some(v) = name
                .strip_prefix('$')
                .and_then(rigel_engine::vars::dynamic_var)
            {
                // `{{$guid}}`, `{{$randomProductName}}`, ...: one value now.
                out.push_str(&v);
            } else {
                if self.secrets.contains(name) {
                    self.unresolved_secrets.insert(name.to_owned());
                }
                out.push_str(&tail[..end + 2]);
            }
            rest = &tail[end + 2..];
        }
        out.push_str(rest);
        out
    }

    fn items(&mut self, f: &Folder, trail: &mut Vec<String>, out: &mut String) {
        for item in &f.items {
            match item {
                Item::Folder(sub) => {
                    trail.push(sub.name.clone());
                    self.items(sub, trail, out);
                    trail.pop();
                }
                Item::Request(r) => {
                    if !matches!(r.request.kind, RequestKind::Http | RequestKind::Graphql) {
                        self.warn(format!(
                            "request \"{}\" is not an HTTP request and was skipped",
                            r.request.name
                        ));
                        continue;
                    }
                    let mut name = trail.clone();
                    name.push(r.request.name.clone());
                    out.push_str(&format!("# {}\n", name.join(" / ").replace('\n', " ")));
                    out.push_str(&self.command(&r.request));
                    out.push('\n');
                }
            }
        }
    }

    fn command(&mut self, r: &Request) -> String {
        let label = format!("request \"{}\"", r.name);
        let mut url = r.url.clone();
        let query: Vec<String> = r
            .params
            .iter()
            .filter(|p| p.enabled)
            .map(|p| {
                if p.value.is_empty() {
                    p.key.clone()
                } else {
                    format!("{}={}", p.key, p.value)
                }
            })
            .collect();
        let mut query = query;
        // Path variables fill `:name` segments.
        for pv in r.path_vars.iter().filter(|p| p.enabled) {
            url = url.replace(&format!(":{}", pv.key), &pv.value);
        }
        let mut args: Vec<String> = Vec::new();
        let mut headers: Vec<(String, String)> = r
            .headers
            .iter()
            .filter(|h| h.enabled)
            .map(|h| (h.key.clone(), h.value.clone()))
            .collect();
        let has =
            |hs: &[(String, String)], n: &str| hs.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));

        match &r.auth {
            Auth::Inherit | Auth::None => {}
            Auth::Basic { username, password } => args.push(format!(
                "-u {}",
                q(&self.sub(&format!("{username}:{password}")))
            )),
            Auth::Digest(d) => args.push(format!(
                "--digest -u {}",
                q(&self.sub(&format!("{}:{}", d.username, d.password)))
            )),
            Auth::Ntlm(n) => args.push(format!(
                "--ntlm -u {}",
                q(&self.sub(&format!("{}:{}", n.username, n.password)))
            )),
            Auth::Bearer { token } => {
                if !has(&headers, "authorization") {
                    headers.push(("Authorization".into(), format!("Bearer {token}")));
                }
            }
            Auth::ApiKey {
                key,
                value,
                location,
            } => match location {
                ApiKeyLocation::Header => headers.push((key.clone(), value.clone())),
                ApiKeyLocation::Query => query.push(format!("{key}={value}")),
            },
            Auth::AwsSigV4(a) => {
                args.push(format!(
                    "--aws-sigv4 {}",
                    q(&format!("aws:amz:{}:{}", a.region, a.service))
                ));
                args.push(format!(
                    "--user {}",
                    q(&self.sub(&format!("{}:{}", a.access_key, a.secret_key)))
                ));
                if let Some(t) = &a.session_token {
                    headers.push(("x-amz-security-token".into(), t.clone()));
                }
            }
            _ => self.warn(format!(
                "{label}: this auth type cannot be expressed as curl options and was dropped"
            )),
        }
        if !query.is_empty() {
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&query.join("&"));
        }

        let mut body_args: Vec<String> = Vec::new();
        match &r.body {
            Body::None => {}
            Body::Json { text } => {
                if !has(&headers, "content-type") {
                    headers.push(("Content-Type".into(), "application/json".into()));
                }
                // The editor's trailing newline is not part of the JSON.
                let text = text.trim_end_matches(['\n', '\r']);
                body_args.push(format!("--data-raw {}", q(&self.sub(text))));
            }
            Body::Raw { text, content_type } => {
                if !has(&headers, "content-type") {
                    headers.push((
                        "Content-Type".into(),
                        content_type.clone().unwrap_or_else(|| "text/plain".into()),
                    ));
                }
                body_args.push(format!("--data-raw {}", q(&self.sub(text))));
            }
            Body::FormUrlencoded { fields } => {
                for f in fields.iter().filter(|f| f.enabled) {
                    body_args.push(format!(
                        "--data-urlencode {}",
                        q(&self.sub(&format!("{}={}", f.key, f.value)))
                    ));
                }
            }
            Body::Multipart { parts } => {
                for p in parts.iter().filter(|p| p.enabled) {
                    let mut v = match &p.file {
                        Some(f) => format!("{}=@{}", p.key, f),
                        None => format!("{}={}", p.key, p.value),
                    };
                    if let Some(ct) = &p.content_type {
                        v.push_str(&format!(";type={ct}"));
                    }
                    body_args.push(format!("-F {}", q(&self.sub(&v))));
                }
            }
            Body::Graphql {
                query: gq,
                variables,
            } => {
                if !has(&headers, "content-type") {
                    headers.push(("Content-Type".into(), "application/json".into()));
                }
                let mut m = serde_json::json!({"query": gq});
                if let Some(v) = variables
                    && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(v)
                {
                    m["variables"] = parsed;
                }
                body_args.push(format!("--data-raw {}", q(&self.sub(&m.to_string()))));
            }
            Body::Binary { path, content_type } => {
                if !has(&headers, "content-type") {
                    headers.push((
                        "Content-Type".into(),
                        content_type
                            .clone()
                            .unwrap_or_else(|| "application/octet-stream".into()),
                    ));
                }
                body_args.push(format!("--data-binary {}", q(&format!("@{path}"))));
            }
        }

        let method = r.method.to_ascii_uppercase();
        let implied = if body_args.is_empty() { "GET" } else { "POST" };
        let mut lines = Vec::new();
        let mut first = String::from("curl");
        if r.settings.follow_redirects {
            first.push_str(" -L");
        }
        if !r.settings.verify_tls {
            first.push_str(" -k");
        }
        if method != implied && !method.is_empty() {
            if method == "HEAD" {
                first.push_str(" -I");
            } else {
                first.push_str(&format!(" -X {method}"));
            }
        }
        first.push(' ');
        first.push_str(&q(&self.sub(&url)));
        lines.push(first);
        if let Some(ms) = r.settings.timeout_ms {
            lines.push(format!("--max-time {}", ms as f64 / 1000.0));
        }
        for (k, v) in headers {
            lines.push(format!("-H {}", q(&self.sub(&format!("{k}: {v}")))));
        }
        lines.extend(args);
        lines.extend(body_args);

        if r.scripts.pre_request.is_some() || r.scripts.tests.is_some() {
            self.warn(format!(
                "{label}: scripts cannot be expressed in curl and were dropped"
            ));
        }
        if r.docs.is_some() {
            self.warn(format!("{label}: documentation was dropped"));
        }
        lines.join(" \\\n  ") + "\n"
    }
}
