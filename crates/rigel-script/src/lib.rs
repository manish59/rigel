//! Sandboxed scripting for Rigel.
//!
//! Every engine implements the same language-neutral contract: a
//! [`ScriptInput`] goes in, a [`ScriptOutput`] comes out. The JavaScript
//! engine ([`js::QuickJsEngine`]) layers the scripting API on top of that
//! contract, as the global `rigel` and its Postman-compatible alias `pm` (the
//! same object, see [`api_name`]). A Python engine only needs to do the same.

pub mod api_name;
pub mod call_info;
pub mod codefirst;
pub mod js;
pub mod otp;
pub mod publish;
#[cfg(feature = "python")]
pub mod python;

use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
pub use rigel_model::ScriptLang;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type VarMap = IndexMap<String, String>;

/// Variable scopes visible to a script (ADR 0030). Resolution precedence, highest first:
/// run values (`local`: what scripts and extract rules set during a run; never written to a
/// file) > test data (`data`) > the selected environment (`environment`). Scripts'
/// `pm.environment`, `pm.collectionVariables` and `pm.globals` read through this lookup and
/// write run values (the last two exist only so imported Postman scripts keep working).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariableScopes {
    /// The selected environment (lowest).
    pub environment: VarMap,
    /// The current test-data row.
    pub data: VarMap,
    /// Run values (highest).
    pub local: VarMap,
}

impl VariableScopes {
    /// The value of `key`: run values, then test data, then the environment.
    pub fn resolve(&self, key: &str) -> Option<&str> {
        [&self.local, &self.data, &self.environment]
            .into_iter()
            .find_map(|m| m.get(key))
            .map(String::as_str)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub key: String,
    pub value: String,
}

/// The request as a script sees it (before variable interpolation in
/// pre-request scripts; after it in test scripts).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<Header>,
    #[serde(default)]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptResponse {
    pub code: u16,
    pub status: String,
    pub headers: Vec<Header>,
    /// Body decoded as UTF-8 (lossy).
    pub body: String,
    pub response_time_ms: u64,
    pub size: u64,
    /// Per-phase timings in milliseconds (`dns`, `connect`, `tls`, `ttfb`,
    /// `download`, `total`, `reused`) as `pm.response.timings`; `null` when unknown.
    #[serde(default)]
    pub timings: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    PreRequest,
    Test,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptInfo {
    pub request_name: String,
    pub request_path: String,
    pub iteration: u32,
    pub iteration_count: u32,
    pub environment_name: Option<String>,
    /// Short id of the run (`pm.run.id`); empty outside a collection run.
    #[serde(default)]
    pub run_id: String,
    /// Seed of `pm.faker` for this script (`None` seeds from the OS).
    #[serde(default)]
    pub seed: Option<u64>,
    /// Which script of the run this is; mixed into the faker seed so scripts
    /// draw different but reproducible values.
    #[serde(default)]
    pub stream: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptInput {
    pub phase: Phase,
    pub variables: VariableScopes,
    pub request: ScriptRequest,
    pub response: Option<ScriptResponse>,
    pub info: ScriptInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TestStatus {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    pub name: String,
    pub status: TestStatus,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleLine {
    pub level: String,
    pub message: String,
    /// Which script printed it (`collection pre-request`, `folder "Users" tests`,
    /// `request tests`); set by the engine, absent for lines it adds itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// `name: None` means "stop the run" (`setNextRequest(null)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextRequest {
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptOutput {
    pub variables: VariableScopes,
    pub request: ScriptRequest,
    #[serde(default)]
    pub tests: Vec<TestResult>,
    #[serde(default)]
    pub console: Vec<ConsoleLine>,
    /// Uncaught error, timeout or memory exhaustion in the user script.
    /// Tests recorded before the error are kept.
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub skip_request: bool,
    #[serde(default)]
    pub next_request: Option<NextRequest>,
    /// Template and data from `pm.visualizer.set`, for the GUI to render.
    #[serde(default)]
    pub visualizer: Option<Visualizer>,
    /// Values from `rigel.evidence.publish(key, value)`, for the step's evidence record
    /// (ADR 0045); see [`publish`].
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub published: std::collections::BTreeMap<String, serde_json::Value>,
}

/// A `pm.visualizer.set(template, data)` call: an HTML template and its data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visualizer {
    pub template: String,
    pub data: serde_json::Value,
}

impl ScriptOutput {
    /// An output that changes nothing, carrying an error.
    pub fn unchanged(input: &ScriptInput, error: impl Into<String>) -> Self {
        Self {
            variables: input.variables.clone(),
            request: input.request.clone(),
            tests: vec![],
            console: vec![],
            error: Some(error.into()),
            skip_request: false,
            next_request: None,
            visualizer: None,
            published: std::collections::BTreeMap::new(),
        }
    }
}

/// Resource limits for one script execution.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout: Duration,
    pub memory_bytes: usize,
    /// Maximum `pm.sendRequest` calls per script.
    pub max_sends: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            memory_bytes: 64 * 1024 * 1024,
            max_sends: 20,
        }
    }
}

#[derive(Debug, Error)]
pub enum ScriptError {
    #[error("{0:?} scripts are not supported yet")]
    Unsupported(ScriptLang),
    #[error("script engine failure: {0}")]
    Internal(String),
}

/// An HTTP request issued by a script (`pm.sendRequest`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<Header>,
    #[serde(default)]
    pub body: Option<String>,
}

/// A cookie as scripts see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieEntry {
    pub name: String,
    pub value: String,
}

/// The only way a script reaches the outside world. The embedder decides
/// what is allowed; every method has a deny-by-default implementation.
pub trait ScriptHost: Send + Sync {
    /// Execute a request within `timeout` (the script's remaining time).
    fn send(&self, _req: HostRequest, _timeout: Duration) -> Result<ScriptResponse, String> {
        Err("pm.sendRequest is not available here".into())
    }
    /// Cookies the jar would send to `url`.
    fn cookies(&self, _url: &str) -> Result<Vec<CookieEntry>, String> {
        Ok(vec![])
    }
    /// Store a `Set-Cookie` style string for `url`.
    fn set_cookie(&self, _url: &str, _set_cookie: &str) -> Result<(), String> {
        Err("cookie jar is not available here".into())
    }
    /// Remove the cookie `name` that applies to `url`.
    fn remove_cookie(&self, _url: &str, _name: &str) -> Result<(), String> {
        Err("cookie jar is not available here".into())
    }
    /// Pause the script for `d` (used by `pm.eventually`). Embedders override
    /// this to return `Err("cancelled")` when the run is cancelled.
    fn sleep(&self, d: Duration) -> Result<(), String> {
        std::thread::sleep(d);
        Ok(())
    }
    /// A fixture by name (`pm.fixtures.get`), as JSON.
    fn fixture(&self, _name: &str) -> Result<serde_json::Value, String> {
        Err("fixtures are not available here".into())
    }
    /// Names of the available fixtures (`pm.fixtures.list`).
    fn fixtures(&self) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    /// Infrastructure probe behind `pm.dns`, `pm.tcp` and `pm.tls`
    /// (`{op: "dns"|"tcp"|"tls", ...}`); may block up to `timeout`.
    fn probe(
        &self,
        _arg: serde_json::Value,
        _timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        Err("network probes are not available here".into())
    }
    /// Code-first test API behind `rigel.send` / `rigel.request` (only
    /// `rigel test` grants it); `arg` is `{op, ...}`.
    fn rigel(
        &self,
        _arg: serde_json::Value,
        _timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        Err("rigel.send is only available in `rigel test` files".into())
    }
    /// A secret by name for `pm.vault.get` (resolved by the run's secret resolver).
    /// Scripts must not log the value; the runner masks it in reports.
    fn vault(&self, _name: &str) -> Result<String, String> {
        Err("pm.vault is not available here".into())
    }
    /// Source of the collection script library file `path` (`lib/x.js`), for
    /// `require("./lib/x")`. Resolved inside the collection only.
    fn library(&self, _path: &str) -> Result<String, String> {
        Err("the script library is not available here".into())
    }
    /// Capture-server call behind `pm.mail`, `pm.webhook` and `pm.sms`; may block
    /// up to `timeout` (the script's remaining time).
    fn capture(
        &self,
        _arg: serde_json::Value,
        _timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        Err("capture servers are not enabled (use `rigel run --capture`)".into())
    }
    /// Interpolate `text` the way request fields are (`pm.variables.replaceIn`):
    /// dynamic variables and template expressions included. `None` when not
    /// available; the script then falls back to plain `{{name}}` lookup.
    fn interpolate(&self, _text: &str, _vars: &VariableScopes) -> Option<String> {
        None
    }
    /// Database call behind `pm.db` (`{op: "query"|"one"|"exec"|"nosql", conn, ...}`);
    /// may block up to `timeout`.
    fn db(&self, _arg: serde_json::Value, _timeout: Duration) -> Result<serde_json::Value, String> {
        Err("pm.db is not available here (databases are not enabled for this run)".into())
    }
    /// Message-wait call behind `pm.messages` (`{op: "waitFor"|"listen", source, ...}`);
    /// may block up to `timeout`.
    fn messages(
        &self,
        _arg: serde_json::Value,
        _timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        Err("pm.messages is not available here (messaging is not enabled for this run)".into())
    }
    /// Integration call behind `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`
    /// (`kind` is `storage`, `logs`, `traces` or `browser`); may block up to `timeout`.
    fn integration(
        &self,
        kind: &str,
        _arg: serde_json::Value,
        _timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        Err(format!(
            "pm.{kind} is not available here (not enabled for this run)"
        ))
    }
}

/// Backend for `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`.
pub trait IntegrationService: Send + Sync + std::fmt::Debug {
    /// Handle one script call of `kind`; blocks up to `timeout`.
    fn call(
        &self,
        kind: &str,
        arg: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String>;
}

/// Backend for `pm.db` (implemented by the embedder over `rigel-db`).
pub trait DbService: Send + Sync + std::fmt::Debug {
    /// Handle one script call; blocks up to `timeout`.
    fn call(&self, arg: serde_json::Value, timeout: Duration) -> Result<serde_json::Value, String>;
}

/// Backend for `pm.messages` (implemented by the embedder over `rigel-queues`).
pub trait MessageService: Send + Sync + std::fmt::Debug {
    /// Handle one script call; blocks up to `timeout`.
    fn call(&self, arg: serde_json::Value, timeout: Duration) -> Result<serde_json::Value, String>;
}

/// Backend for `pm.mail` / `pm.webhook` / `pm.sms` (implemented by `rigel-capture`).
pub trait CaptureService: Send + Sync + std::fmt::Debug {
    /// Handle one script call (`{op, channel, filter, options}`); blocks up to `timeout`.
    fn call(&self, arg: serde_json::Value, timeout: Duration) -> Result<serde_json::Value, String>;
}

/// Shared handle to a [`ScriptHost`].
pub type HostRef = Arc<dyn ScriptHost>;

/// A sandboxed script engine. Implementations must not give scripts
/// access to the file system, network or process unless explicitly granted.
pub trait ScriptEngine: Send + Sync {
    fn lang(&self) -> ScriptLang;
    fn run(
        &self,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
    ) -> Result<ScriptOutput, ScriptError>;

    /// Like [`run`](Self::run), with a host for `pm.sendRequest` and cookies.
    fn run_with_host(
        &self,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
        _host: Option<HostRef>,
    ) -> Result<ScriptOutput, ScriptError> {
        self.run(code, input, limits)
    }
}

/// The set of available engines, selected by a script's `lang`.
pub struct Engines {
    engines: Vec<Box<dyn ScriptEngine>>,
}

impl Default for Engines {
    fn default() -> Self {
        Self {
            engines: vec![
                Box::new(js::QuickJsEngine),
                #[cfg(feature = "python")]
                Box::new(python::PythonEngine),
            ],
        }
    }
}

impl Engines {
    pub fn with(mut self, engine: Box<dyn ScriptEngine>) -> Self {
        self.engines.retain(|e| e.lang() != engine.lang());
        self.engines.push(engine);
        self
    }

    pub fn run(
        &self,
        lang: ScriptLang,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
    ) -> Result<ScriptOutput, ScriptError> {
        self.engines
            .iter()
            .find(|e| e.lang() == lang)
            .ok_or(ScriptError::Unsupported(lang))?
            .run(code, input, limits)
    }

    /// Like [`run`](Self::run), granting the script a host.
    pub fn run_with_host(
        &self,
        lang: ScriptLang,
        code: &str,
        input: &ScriptInput,
        limits: &Limits,
        host: Option<HostRef>,
    ) -> Result<ScriptOutput, ScriptError> {
        self.engines
            .iter()
            .find(|e| e.lang() == lang)
            .ok_or(ScriptError::Unsupported(lang))?
            .run_with_host(code, input, limits, host)
    }
}

/// One `pm.faker` function in the catalog shown by the Scripts helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FakerFn {
    /// JS name (`firstName`); Python uses the snake_case form.
    pub name: &'static str,
    /// Example arguments, as written inside the parentheses.
    pub args: &'static str,
    /// One-line description.
    pub doc: &'static str,
}

const fn fk(name: &'static str, args: &'static str, doc: &'static str) -> FakerFn {
    FakerFn { name, args, doc }
}

/// Every `pm.faker` function, identical in JavaScript and Python scripts.
pub const FAKER_CATALOG: &[FakerFn] = &[
    fk("int", "1, 100", "Whole number between min and max"),
    fk("float", "0, 1", "Decimal number between min and max"),
    fk("bool", "", "true or false"),
    fk("choice", "['a', 'b', 'c']", "One item of a list"),
    fk("digits", "6", "A string of n digits"),
    fk("string", "8", "Random lowercase alphanumeric string"),
    fk("uuid", "", "Version 4 UUID"),
    fk("firstName", "", "First name"),
    fk("lastName", "", "Last name"),
    fk("name", "", "Full name"),
    fk("username", "", "User name such as ava.smith42"),
    fk("email", "", "Email address on example.com"),
    fk("phone", "", "Phone number"),
    fk("company", "", "Company name"),
    fk("city", "", "City"),
    fk("address", "", "Street address"),
    fk("word", "", "One word"),
    fk("words", "3", "n words"),
    fk("sentence", "", "A sentence"),
    fk("ip", "", "IPv4 address"),
    fk("date", "", "Date (YYYY-MM-DD) between 2000 and 2030"),
];

impl FakerFn {
    /// Snippet to insert into a script of the given language.
    pub fn snippet(&self, lang: ScriptLang) -> String {
        let name = if lang == ScriptLang::Python {
            let mut out = String::new();
            for c in self.name.chars() {
                if c.is_ascii_uppercase() {
                    out.push('_');
                    out.push(c.to_ascii_lowercase());
                } else {
                    out.push(c);
                }
            }
            out
        } else {
            self.name.to_owned()
        };
        format!("pm.faker.{name}({})", self.args)
    }
}

#[cfg(test)]
mod faker_catalog_tests {
    use super::*;

    #[test]
    fn snippets_follow_language_naming() {
        let f = FAKER_CATALOG
            .iter()
            .find(|f| f.name == "firstName")
            .unwrap();
        assert_eq!(f.snippet(ScriptLang::Js), "pm.faker.firstName()");
        assert_eq!(f.snippet(ScriptLang::Python), "pm.faker.first_name()");
        assert_eq!(FAKER_CATALOG.len(), 21);
    }
}
