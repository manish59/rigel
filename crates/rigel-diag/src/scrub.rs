//! Masking for everything that leaves the machine in a problem report.
//!
//! Order matters: environment values first (longest first, so `PATH` wins over the
//! home directory inside it), then URLs (userinfo, query string and fragment go),
//! then the secret detectors of `rigel-secretscan`, then credential-shaped headers
//! and `key=value` pairs, and last the home directory (`~`) and the user name.

use std::sync::OnceLock;

use regex::{Captures, Regex};

/// What masked text is replaced with.
pub const MASK: &str = "[REDACTED]";

/// Environment variables whose values are never substituted by name: they are
/// handled by the home-path rule, or are too generic to be worth masking.
const ENV_SKIP: &[&str] = &[
    "HOME",
    "USERPROFILE",
    // Windows: `\Users\<name>` (the home path without its drive), handled by the home rule;
    // masking it by name first left `C:$HOMEPATH` instead of `~`.
    "HOMEPATH",
    "PWD",
    "OLDPWD",
    "USER",
    "USERNAME",
    "LOGNAME",
    "SHLVL",
    "_",
];

/// Shortest environment value that is masked (shorter ones match too much text).
const ENV_MIN_LEN: usize = 6;

/// Masks secrets, environment values, URL credentials and the home path.
#[derive(Debug, Clone, Default)]
pub struct Scrubber {
    homes: Vec<String>,
    user: Option<Regex>,
    /// `(value, name)`, longest value first.
    env: Vec<(String, String)>,
}

impl Scrubber {
    /// A scrubber for this process: its home directory, user name and environment.
    pub fn from_process() -> Self {
        let home = directories::BaseDirs::new()
            .map(|d| d.home_dir().to_string_lossy().into_owned())
            .or_else(|| std::env::var("HOME").ok());
        let user = ["USER", "USERNAME", "LOGNAME"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
        Self::new(home.as_deref(), user.as_deref(), std::env::vars())
    }

    /// A scrubber with an explicit home directory, user name and environment.
    pub fn new(
        home: Option<&str>,
        user: Option<&str>,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let mut homes = Vec::new();
        if let Some(h) = home.map(|h| h.trim_end_matches(['/', '\\']))
            && h.len() > 1
        {
            homes.push(h.to_owned());
            // macOS temp and canonicalized paths may show the same home via /private.
            if h.starts_with('/') {
                homes.push(format!("/private{h}"));
            }
        }
        homes.sort_by_key(|h| std::cmp::Reverse(h.len()));
        let user = user
            .filter(|u| u.chars().count() >= 3)
            .and_then(|u| Regex::new(&format!(r"\b{}\b", regex::escape(u))).ok());
        let mut env: Vec<(String, String)> = env
            .into_iter()
            .filter(|(k, v)| {
                !ENV_SKIP.contains(&k.as_str())
                    && v.chars().count() >= ENV_MIN_LEN
                    && !v.chars().all(|c| c.is_ascii_digit())
                    && !matches!(v.to_ascii_lowercase().as_str(), "true" | "false")
                    && !homes.iter().any(|h| h == v.trim_end_matches(['/', '\\']))
            })
            .map(|(k, v)| (v, k))
            .collect();
        env.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.1.cmp(&b.1)));
        env.dedup_by(|a, b| a.0 == b.0);
        Self { homes, user, env }
    }

    /// Mask `text` (see the module docs for what is masked).
    pub fn scrub(&self, text: &str) -> String {
        let mut s = text.to_owned();
        for (value, name) in &self.env {
            if s.contains(value.as_str()) {
                s = s.replace(value.as_str(), &format!("${name}"));
            }
        }
        s = url_re()
            .replace_all(&s, |c: &Captures| scrub_url(&c[0]))
            .into_owned();
        s = rigel_secretscan::redact_text(&s);
        // Credential-shaped words after `Bearer`/`Basic`/`token` (not any word:
        // "Basic challenge" and "token endpoint" stay readable).
        s = rigel_secretscan::mask_credentials(&s, MASK);
        s = header_re().replace_all(&s, "$1$2[REDACTED]").into_owned();
        s = kv_re()
            .replace_all(&s, |c: &Captures| {
                // A bare `token:` is prose ("auth token: token endpoint returned
                // HTTP 401"); `token=…` and a quoted `"token": …` are values.
                let sep = &c[2];
                let prose = c[1].eq_ignore_ascii_case("token")
                    && !sep.contains('=')
                    && !sep.starts_with(['"', '\'']);
                if prose || c[0].contains("[REDACTED") {
                    c[0].to_owned()
                } else {
                    format!("{}{}{MASK}", &c[1], &c[2])
                }
            })
            .into_owned();
        for h in &self.homes {
            s = replace_home(&s, h);
        }
        if let Some(re) = &self.user {
            s = re.replace_all(&s, "$$USER").into_owned();
        }
        s
    }
}

/// Mask `text` with the process-wide scrubber (built once, on first use).
pub fn scrub(text: &str) -> String {
    process().scrub(text)
}

/// The process-wide scrubber (home, user and environment read once).
pub fn process() -> &'static Scrubber {
    static S: OnceLock<Scrubber> = OnceLock::new();
    S.get_or_init(Scrubber::from_process)
}

/// Replace `home` with `~` where it is a whole path prefix (not `/Users/ann2` for `/Users/ann`).
fn replace_home(s: &str, home: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(home) {
        let after = &rest[i + home.len()..];
        let boundary = after
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '.'));
        out.push_str(&rest[..i]);
        out.push_str(if boundary { "~" } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Credential-carrying headers: the whole value goes.
fn header_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?im)\b((?:proxy-)?authorization|cookie|set-cookie|x-api-key|api-key|x-auth-token|x-access-token|x-csrf-token|x-xsrf-token|x-amz-security-token|x-goog-api-key)(["']?\s*[:=]\s*)[^\r\n]+"#,
        )
        .expect("static pattern")
    })
}

/// `password=…`, `"token": "…"`, `client_secret: …`.
fn kv_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(password|passwd|pwd|secret|client_secret|token|access_token|refresh_token|id_token|api_key|apikey|private_key|session|sessionid)(["']?\s*[:=]\s*["']?)[^\s"',;&\]\)}]+"#,
        )
        .expect("static pattern")
    })
}

fn url_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"\b[a-zA-Z][a-zA-Z0-9+.\-]*://[^\s"'<>()\[\]{}`]+"#).expect("static pattern")
    })
}

/// Drop userinfo, the query string and the fragment; keep scheme, host and path.
fn scrub_url(u: &str) -> String {
    let Some(i) = u.find("://") else {
        return u.to_owned();
    };
    let (scheme, rest) = (&u[..i + 3], &u[i + 3..]);
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    let authority = match authority.rfind('@') {
        Some(at) => format!("{MASK}@{}", &authority[at + 1..]),
        None => authority.to_owned(),
    };
    let tail = tail.split('#').next().unwrap_or("");
    let tail = match tail.split_once('?') {
        Some((path, q)) if !q.is_empty() => format!("{path}?{MASK}"),
        Some((path, _)) => path.to_owned(),
        None => tail.to_owned(),
    };
    format!("{scheme}{authority}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sc() -> Scrubber {
        Scrubber::new(
            Some("/Users/ann"),
            Some("ann"),
            [
                ("MY_TOKEN".to_owned(), "s3cr3t-value-123".to_owned()),
                ("SHORT".to_owned(), "abc".to_owned()),
                ("HOME".to_owned(), "/Users/ann".to_owned()),
                ("FLAG".to_owned(), "true".to_owned()),
            ],
        )
    }

    #[test]
    fn a_windows_home_becomes_tilde_not_homepath() {
        let s = Scrubber::new(
            Some(r"C:\Users\runneradmin"),
            Some("runneradmin"),
            [("HOMEPATH".to_owned(), r"\Users\runneradmin".to_owned())],
        );
        let out = s.scrub(r"saved in C:\Users\runneradmin/proj");
        assert_eq!(out, "saved in ~/proj");
    }

    #[test]
    fn github_and_aws_tokens_never_appear() {
        let gh = "ghp_aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5";
        let aws = "AKIAZ7QW3RT5YU8IO2PL";
        let secret = "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYzEXAMPLQKZ";
        let out = sc().scrub(&format!("token {gh} and key {aws}\n{secret}"));
        assert!(!out.contains(gh), "{out}");
        assert!(!out.contains(aws), "{out}");
        assert!(!out.contains("wJalrXUtnFEMI"), "{out}");
        assert!(out.contains(MASK));
    }

    #[test]
    fn authorization_and_cookie_headers_are_masked() {
        let out = sc().scrub(
            "Authorization: Bearer abc.def\ncookie: sid=1234567; theme=dark\nX-Api-Key: k1\nAccept: */*",
        );
        assert!(!out.contains("abc.def"), "{out}");
        assert!(!out.contains("sid=1234567"), "{out}");
        assert!(!out.contains("k1"), "{out}");
        assert!(out.contains("Accept: */*"));
        assert!(out.contains("Authorization: [REDACTED]"));
    }

    #[test]
    fn short_bearer_tokens_and_key_values_are_masked() {
        let out =
            sc().scrub(r#"sent Bearer tok12345 with {"password": "hunter22", "token":"zz9"}"#);
        assert!(!out.contains("tok12345"), "{out}");
        assert!(!out.contains("hunter22"), "{out}");
        assert!(!out.contains("zz9"), "{out}");
    }

    #[test]
    fn url_query_strings_userinfo_and_fragments_are_dropped() {
        let out = sc().scrub(
            "GET https://bob:pw@api.example.com:8443/v1/users?api_key=XYZ&x=1#frag failed; see http://h/p?",
        );
        assert!(!out.contains("XYZ"), "{out}");
        assert!(!out.contains("bob"), "{out}");
        assert!(!out.contains(":pw"), "{out}");
        assert!(!out.contains("frag"), "{out}");
        assert!(
            out.contains("https://[REDACTED]@api.example.com:8443/v1/users?[REDACTED]"),
            "{out}"
        );
        assert!(out.ends_with("see http://h/p"), "{out}");
    }

    #[test]
    fn home_path_becomes_tilde_and_user_name_is_masked() {
        let out =
            sc().scrub("open /Users/ann/proj/a.toml; /Users/anna/x; /private/Users/ann/t; ann");
        assert!(out.contains("~/proj/a.toml"), "{out}");
        assert!(
            out.contains("/Users/anna/x"),
            "only whole path components: {out}"
        );
        assert!(out.contains("; ~/t"), "{out}");
        assert!(out.ends_with("$USER"), "{out}");
        let w = Scrubber::new(Some(r"C:\Users\ann"), None, []);
        assert_eq!(w.scrub(r"at C:\Users\ann\src\x.rs"), r"at ~\src\x.rs");
    }

    #[test]
    fn environment_values_are_replaced_by_their_name() {
        let out = sc().scrub("connected with s3cr3t-value-123 (abc, true)");
        assert_eq!(out, "connected with $MY_TOKEN (abc, true)");
    }

    #[test]
    fn words_after_scheme_names_are_not_secrets() {
        for t in [
            "test Basic challenge failed",
            "test token accepted passed",
            "auth token: token endpoint returned HTTP 401",
            "Digest challenge answered",
        ] {
            assert_eq!(sc().scrub(t), t);
        }
    }

    #[test]
    fn credential_shapes_after_scheme_names_are_masked() {
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{}.c2ln", "eyJzdWIiOiIxIn0");
        let out = sc().scrub(&format!(
            "sent Basic dXNlcjpwYXNz and Bearer {jwt} and token=plainword"
        ));
        assert!(!out.contains("dXNlcjpwYXNz"), "{out}");
        assert!(!out.contains("eyJzdWIi"), "{out}");
        assert!(!out.contains("plainword"), "{out}");
        assert!(!out.contains("]]"), "{out}");
    }

    #[test]
    fn plain_text_is_unchanged() {
        let t = "Rigel 0.1.0 on macOS 15.2 (aarch64): Cannot open folder";
        assert_eq!(sc().scrub(t), t);
    }
}
