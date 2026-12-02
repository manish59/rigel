//! Sandboxed scripting for Rigel.
//!
//! Every engine implements the same language-neutral contract: a
//! [`ScriptInput`] goes in, a [`ScriptOutput`] comes out. The JavaScript
//! engine ([`js::QuickJsEngine`]) layers a Postman-compatible `pm` API on
//! top of that contract. A Python engine only needs to do the same.

pub mod js;

use std::time::Duration;

use indexmap::IndexMap;
pub use rigel_model::ScriptLang;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type VarMap = IndexMap<String, String>;

/// Variable scopes visible to a script. Resolution precedence, highest
/// first: `local` > `data` > `environment` > `collection` > `globals`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariableScopes {
    pub globals: VarMap,
    pub collection: VarMap,
    pub environment: VarMap,
    pub data: VarMap,
    pub local: VarMap,
}

impl VariableScopes {
    pub fn resolve(&self, key: &str) -> Option<&str> {
        [
            &self.local,
            &self.data,
            &self.environment,
            &self.collection,
            &self.globals,
        ]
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
        }
    }
}

/// Resource limits for one script execution.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout: Duration,
    pub memory_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            memory_bytes: 64 * 1024 * 1024,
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
}

/// The set of available engines, selected by a script's `lang`.
pub struct Engines {
    engines: Vec<Box<dyn ScriptEngine>>,
}

impl Default for Engines {
    fn default() -> Self {
        Self {
            engines: vec![Box::new(js::QuickJsEngine)],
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
}
