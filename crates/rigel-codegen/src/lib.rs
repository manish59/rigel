//! Code snippet generation: turn a resolved [`PreparedRequest`] into
//! ready-to-run code for 20+ languages and tools.

mod esc;
mod jvm;
mod native;
mod other;
mod script;
mod shell;

use rigel_engine::{PreparedBody, PreparedRequest};

/// Indentation used in generated code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indent {
    /// N spaces.
    Spaces(u8),
    /// One tab per level.
    Tab,
}

/// Generation options.
#[derive(Debug, Clone)]
pub struct CodegenOptions {
    /// Indentation style.
    pub indent: Indent,
    /// Follow redirects (default true).
    pub follow_redirects: bool,
    /// Request timeout in milliseconds, if any.
    pub timeout_ms: Option<u64>,
    /// Trim leading/trailing whitespace of text bodies.
    pub trim_body: bool,
    /// Include headers a client adds by itself (`Host`, `Content-Length`,
    /// `Connection`, `Accept-Encoding`, `Transfer-Encoding`).
    pub include_auto_headers: bool,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            indent: Indent::Spaces(4),
            follow_redirects: true,
            timeout_ms: None,
            trim_body: false,
            include_auto_headers: true,
        }
    }
}

impl CodegenOptions {
    pub(crate) fn ind(&self, level: usize) -> String {
        match self.indent {
            Indent::Tab => "\t".repeat(level),
            Indent::Spaces(n) => " ".repeat(n as usize * level),
        }
    }
}

/// A supported output target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    CurlBash,
    CurlCmd,
    CurlPowerShell,
    Httpie,
    Wget,
    PythonRequests,
    PythonHttpx,
    PythonHttpClient,
    JavascriptFetch,
    JavascriptAxios,
    NodeHttps,
    GoNetHttp,
    RustReqwest,
    JavaHttp,
    JavaOkhttp,
    KotlinOkhttp,
    CsharpHttpclient,
    PhpCurl,
    PhpGuzzle,
    RubyNetHttp,
    ElixirReq,
    SwiftUrlsession,
    DartHttp,
    PowershellRestmethod,
}

/// Static description of a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetInfo {
    /// Stable id used on the command line (`python-requests`).
    pub id: &'static str,
    /// Human-readable label.
    pub label: &'static str,
    /// Language id for syntax highlighting.
    pub language: &'static str,
    /// The target.
    pub target: Target,
}

const fn ti(
    id: &'static str,
    label: &'static str,
    language: &'static str,
    target: Target,
) -> TargetInfo {
    TargetInfo {
        id,
        label,
        language,
        target,
    }
}

static TARGETS: [TargetInfo; 24] = [
    ti("curl", "cURL (bash)", "bash", Target::CurlBash),
    ti("curl-cmd", "cURL (Windows cmd)", "batch", Target::CurlCmd),
    ti(
        "curl-powershell",
        "cURL (PowerShell)",
        "powershell",
        Target::CurlPowerShell,
    ),
    ti("httpie", "HTTPie", "bash", Target::Httpie),
    ti("wget", "Wget", "bash", Target::Wget),
    ti(
        "python-requests",
        "Python (requests)",
        "python",
        Target::PythonRequests,
    ),
    ti(
        "python-httpx",
        "Python (httpx)",
        "python",
        Target::PythonHttpx,
    ),
    ti(
        "python-http-client",
        "Python (http.client)",
        "python",
        Target::PythonHttpClient,
    ),
    ti(
        "javascript-fetch",
        "JavaScript (fetch)",
        "javascript",
        Target::JavascriptFetch,
    ),
    ti(
        "javascript-axios",
        "JavaScript (axios)",
        "javascript",
        Target::JavascriptAxios,
    ),
    ti(
        "node-https",
        "Node.js (https)",
        "javascript",
        Target::NodeHttps,
    ),
    ti("go-net-http", "Go (net/http)", "go", Target::GoNetHttp),
    ti(
        "rust-reqwest",
        "Rust (reqwest)",
        "rust",
        Target::RustReqwest,
    ),
    ti(
        "java-http",
        "Java (java.net.http)",
        "java",
        Target::JavaHttp,
    ),
    ti("java-okhttp", "Java (OkHttp)", "java", Target::JavaOkhttp),
    ti(
        "kotlin-okhttp",
        "Kotlin (OkHttp)",
        "kotlin",
        Target::KotlinOkhttp,
    ),
    ti(
        "csharp-httpclient",
        "C# (HttpClient)",
        "csharp",
        Target::CsharpHttpclient,
    ),
    ti("php-curl", "PHP (cURL)", "php", Target::PhpCurl),
    ti("php-guzzle", "PHP (Guzzle)", "php", Target::PhpGuzzle),
    ti(
        "ruby-net-http",
        "Ruby (Net::HTTP)",
        "ruby",
        Target::RubyNetHttp,
    ),
    ti("elixir-req", "Elixir (Req)", "elixir", Target::ElixirReq),
    ti(
        "swift-urlsession",
        "Swift (URLSession)",
        "swift",
        Target::SwiftUrlsession,
    ),
    ti("dart-http", "Dart (http)", "dart", Target::DartHttp),
    ti(
        "powershell-restmethod",
        "PowerShell (Invoke-RestMethod)",
        "powershell",
        Target::PowershellRestmethod,
    ),
];

/// All supported targets.
pub fn targets() -> &'static [TargetInfo] {
    &TARGETS
}

impl Target {
    /// Look a target up by its id.
    pub fn from_id(id: &str) -> Option<Target> {
        TARGETS.iter().find(|t| t.id == id).map(|t| t.target)
    }

    /// Static description of this target.
    pub fn info(self) -> &'static TargetInfo {
        // Every variant is in TARGETS; the fallback is unreachable.
        TARGETS
            .iter()
            .find(|t| t.target == self)
            .unwrap_or(&TARGETS[0])
    }
}

/// A multipart part reduced to what snippets need.
pub(crate) enum PartKind {
    Text(String),
    /// File reference (path as known to the prepared request).
    File(String),
}

pub(crate) struct Part {
    pub key: String,
    pub kind: PartKind,
    /// Explicit per-part `Content-Type`, when set.
    pub content_type: Option<String>,
}

pub(crate) enum NBody {
    None,
    Text(String),
    /// Non-UTF-8 bytes, referenced as a file.
    Binary,
    Multipart(Vec<Part>),
}

/// File name used where a binary body is read from disk.
pub(crate) const BODY_FILE: &str = "body.bin";

/// Request reduced to language-neutral pieces.
pub(crate) struct Norm {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: NBody,
}

impl Norm {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn has_body(&self) -> bool {
        !matches!(self.body, NBody::None)
    }

    pub(crate) fn is_multipart(&self) -> bool {
        matches!(self.body, NBody::Multipart(_))
    }
}

const AUTO_HEADERS: [&str; 5] = [
    "host",
    "content-length",
    "connection",
    "accept-encoding",
    "transfer-encoding",
];

fn normalize(req: &PreparedRequest, o: &CodegenOptions) -> Norm {
    let headers = req
        .headers
        .iter()
        .filter(|h| {
            o.include_auto_headers || !AUTO_HEADERS.iter().any(|a| h.key.eq_ignore_ascii_case(a))
        })
        .map(|h| (h.key.clone(), h.value.clone()))
        .collect();
    let body = match &req.body {
        PreparedBody::None => NBody::None,
        PreparedBody::Bytes(b) if b.is_empty() => NBody::None,
        PreparedBody::Bytes(b) => match std::str::from_utf8(b) {
            Ok(s) if o.trim_body => NBody::Text(s.trim().to_owned()),
            Ok(s) => NBody::Text(s.to_owned()),
            Err(_) => NBody::Binary,
        },
        PreparedBody::File { .. } => NBody::Binary,
        PreparedBody::Multipart(parts) => NBody::Multipart(
            parts
                .iter()
                .map(|p| {
                    let kind = match (&p.file_name, std::str::from_utf8(&p.value)) {
                        (Some(f), _) => PartKind::File(f.clone()),
                        (None, _) if p.path.is_some() => PartKind::File(p.key.clone()),
                        (None, Ok(s)) => PartKind::Text(s.to_owned()),
                        (None, Err(_)) => PartKind::File(p.key.clone()),
                    };
                    Part {
                        key: p.key.clone(),
                        kind,
                        content_type: p.content_type.clone(),
                    }
                })
                .collect(),
        ),
    };
    Norm {
        method: req.method.clone(),
        url: req.url.clone(),
        headers,
        body,
    }
}

/// Seconds as a short decimal string (`30`, `0.5`).
pub(crate) fn secs(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        (ms / 1000).to_string()
    } else {
        let s = format!("{:.3}", ms as f64 / 1000.0);
        s.trim_end_matches('0').to_owned()
    }
}

/// Generate a code snippet for `req` in the given `target` language.
pub fn generate(req: &PreparedRequest, target: Target, opts: &CodegenOptions) -> String {
    let n = normalize(req, opts);
    let o = opts;
    let mut out = match target {
        Target::CurlBash => shell::curl(&n, o, shell::Flavor::Bash),
        Target::CurlCmd => shell::curl(&n, o, shell::Flavor::Cmd),
        Target::CurlPowerShell => shell::curl(&n, o, shell::Flavor::PowerShell),
        Target::Httpie => shell::httpie(&n, o),
        Target::Wget => shell::wget(&n, o),
        Target::PythonRequests => script::python_requests(&n, o),
        Target::PythonHttpx => script::python_httpx(&n, o),
        Target::PythonHttpClient => script::python_http_client(&n, o),
        Target::JavascriptFetch => script::js_fetch(&n, o),
        Target::JavascriptAxios => script::js_axios(&n, o),
        Target::NodeHttps => script::node_https(&n, o),
        Target::GoNetHttp => native::go(&n, o),
        Target::RustReqwest => native::rust_reqwest(&n, o),
        Target::JavaHttp => jvm::java_http(&n, o),
        Target::JavaOkhttp => jvm::okhttp(&n, o, false),
        Target::KotlinOkhttp => jvm::okhttp(&n, o, true),
        Target::CsharpHttpclient => other::csharp(&n, o),
        Target::PhpCurl => other::php_curl(&n, o),
        Target::PhpGuzzle => other::php_guzzle(&n, o),
        Target::RubyNetHttp => other::ruby(&n, o),
        Target::ElixirReq => other::elixir_req(&n, o),
        Target::SwiftUrlsession => other::swift(&n, o),
        Target::DartHttp => other::dart(&n, o),
        Target::PowershellRestmethod => other::powershell(&n, o),
    };
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Split a URL into (scheme, host, port, path-and-query). Falls back to
/// treating the whole string as the path on parse failure.
pub(crate) fn split_url(url: &str) -> (String, String, Option<u16>, String) {
    match url::Url::parse(url) {
        Ok(u) => {
            let mut pq = u.path().to_owned();
            if let Some(q) = u.query() {
                pq.push('?');
                pq.push_str(q);
            }
            (
                u.scheme().to_owned(),
                u.host_str().unwrap_or("").to_owned(),
                u.port(),
                pq,
            )
        }
        Err(_) => ("http".into(), String::new(), None, url.to_owned()),
    }
}

#[cfg(test)]
mod tests;
