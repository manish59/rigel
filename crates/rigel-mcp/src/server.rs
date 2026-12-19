//! The MCP server: tools, guardrails, masking and audit wired together.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::RegexBuilder;
use rigel_engine::auth::{self, AuthContext, TokenCache};
use rigel_engine::http::{prepare, script_view};
use rigel_engine::single::SendGuard;
use rigel_engine::{
    HttpClient, HttpResponse, PreparedBody, PreparedRequest, RunOptions, Runner, Trust, interpolate,
};
use rigel_model::fs::{FsError, load_collection};
use rigel_model::{Auth, Body, Collection, Environment, Folder, Item, Request, RequestSettings};
use rigel_script::{Engines, TestStatus, VarMap, VariableScopes};
use rigel_workspace::{ResponseCache, ResponseMeta, ResponseRef};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::ElicitationError;
use rmcp::{Peer, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::audit::{Audit, AuditEntry, now_ms};
use crate::authoring;
use crate::guide;
use crate::policy::{Decision, EffectivePolicy, Origin, RateLimiter, default_advisory};
use crate::protocol::{AgentProtocolPolicy, governed, load_governance};
use crate::redact::{Redactor, is_sensitive_header};
use crate::shape;
use crate::validation;
use crate::writes::{self, ScriptWrites, WriteAction, WriteScope};

#[path = "freeze.rs"]
mod freeze;
#[path = "verify_change.rs"]
mod verify_change;

/// Default cap on bytes of content returned by `get_response`.
const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024;
/// Bodies at most this large are returned inline instead of summarised.
const INLINE_BODY_BYTES: usize = 1024;
/// Response handles kept per server.
const MAX_HANDLES: usize = 512;
/// Hard cap on the text of any tool result when no policy cap applies.
const HARD_RESULT_BYTES: usize = 64 * 1024;
/// Slack added to a policy cap for the envelope around capped content.
const ENVELOPE_SLACK: usize = 8 * 1024;
/// Longest per-request timeout an agent may ask for.
const MAX_AGENT_TIMEOUT_MS: u64 = 120_000;
/// Redirect hops followed (each one is policy-checked).
const MAX_REDIRECTS: usize = 10;
/// Failures listed by `run_collection`.
const MAX_FAILURES: usize = 50;
/// Error of every tool that needs a project, while the session has none.
const NO_PROJECT: &str = "no Rigel project here yet: call create_project first";
/// Error of every tool that needs a collection, in a project that has none.
const NO_COLLECTION_BASE: &str = "this Rigel project has no collection yet: ask the user to run `rigel new collections/my-api` in the project folder (or add a folder with a rigel.toml), then restart the MCP server.";
/// Tools that work without a project.
const NO_PROJECT_TOOLS: [&str; 2] = ["create_project", "validation_guide"];

/// Tools exposed in the `core` MCP profile (essential API/E2E workflow).
pub const CORE_TOOLS: &[&str] = &[
    "create_project",
    "project_overview",
    "list_collections",
    "list_requests",
    "describe_request",
    "list_environments",
    "run_request",
    "send_request",
    "get_response",
    "run",
    "run_collection",
    "create_item",
    "update_item",
    "create_cross_test",
    "validate",
    "prove",
    "verify_change",
];

/// Additional tools enabled in the `validation` MCP profile (GxP/SOX validation, reports,
/// agent-parity authoring, and folder fixtures).
pub const VALIDATION_ONLY_TOOLS: &[&str] = &[
    "validation_guide",
    "list_requirements",
    "add_requirement",
    "update_requirement",
    "create_test_case",
    "traceability",
    "run_protocol",
    "protocol_status",
    "verify_evidence",
    "render_report",
    "set_env_var",
    "set_folder_order",
    "delete_item",
    "summarize",
    "start_fixtures",
    "reset_fixtures",
    "stop_fixtures",
];

/// Additional tools enabled only in the `all` MCP profile. Every registered MCP tool must
/// appear in exactly one of `CORE_TOOLS`, `VALIDATION_ONLY_TOOLS`, or `ALL_ONLY_TOOLS`
/// (enforced by unit tests so new tools never silently fall through).
pub const ALL_ONLY_TOOLS: &[&str] = &[
    "create_connection",
    "test_connection",
    "history",
    "coverage",
];

/// Which subset of MCP tools the server exposes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolProfile {
    /// Essential API exploration, authoring, execution and change verification tools.
    Core,
    /// `Core` plus GxP/SOX validation, traceability, protocol run and report tools.
    Validation,
    /// Every registered tool (default for [`McpConfig::with_defaults`] for library compatibility).
    #[default]
    All,
}

impl ToolProfile {
    /// Parse a profile name (`core`, `validation`, `all`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "core" => Some(Self::Core),
            "validation" => Some(Self::Validation),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    /// Lowercase profile name (`"core"`, `"validation"`, `"all"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Validation => "validation",
            Self::All => "all",
        }
    }

    /// Smallest profile that includes `tool`.
    pub fn min_profile_for(tool: &str) -> Self {
        if CORE_TOOLS.contains(&tool) {
            Self::Core
        } else if VALIDATION_ONLY_TOOLS.contains(&tool) {
            Self::Validation
        } else {
            Self::All
        }
    }

    /// Whether `tool` is enabled under this profile.
    pub fn allows(self, tool: &str) -> bool {
        match self {
            Self::All => true,
            Self::Validation => {
                matches!(Self::min_profile_for(tool), Self::Core | Self::Validation)
            }
            Self::Core => Self::min_profile_for(tool) == Self::Core,
        }
    }
}

/// Server configuration.
#[derive(Debug, Clone)]
pub struct McpConfig {
    /// Collection directories the agent may use.
    pub collections: Vec<PathBuf>,
    /// Directory for the response cache.
    pub cache_dir: PathBuf,
    /// Directory holding `agent-history.jsonl`.
    pub data_dir: PathBuf,
    /// User-level policy file (`~/.config/rigel/agent-policy.toml`).
    pub user_policy: Option<PathBuf>,
    /// Default request timeout.
    pub request_timeout: Duration,
    /// Response cache size bound.
    pub max_cache_bytes: u64,
    /// Collection roots (or ancestors) trusted to run scripts, request-level
    /// proxy/TLS overrides and file reads. Anything else runs restricted.
    pub trusted_roots: Vec<PathBuf>,
    /// The folder `create_project` may create a project in, or inside (the directory the
    /// server was started in). `None` disables `create_project`.
    pub create_root: Option<PathBuf>,
    /// `create_root` is the user's home folder: `create_project` needs a `dir` naming a new
    /// folder below it and the user's confirmation in the client (MCP elicitation), and never
    /// creates the project at the home folder itself (ADR 0048).
    pub create_in_home: bool,
    /// A project that exists but has no collection yet (the server starts anyway; tools that
    /// need a collection say how to add one). `None` when collections are served or when
    /// there is no project at all.
    pub project_root: Option<PathBuf>,
    /// A person set `--allow-agent-writes`: data-changing agent actions run without asking.
    /// Writes in a production environment still ask every time. Never on by default.
    pub allow_agent_writes: bool,
    /// Which subset of MCP tools to advertise and allow (`All` by default for library callers;
    /// `rigel mcp` CLI defaults to `Core`).
    pub profile: ToolProfile,
}

impl McpConfig {
    /// Defaults from the OS app directories.
    pub fn with_defaults(collections: Vec<PathBuf>) -> Self {
        let dirs = directories::ProjectDirs::from("dev", "rigel", "Rigel");
        Self {
            collections,
            cache_dir: dirs
                .as_ref()
                .map_or_else(
                    || std::env::temp_dir().join("rigel"),
                    |d| d.cache_dir().to_owned(),
                )
                .join("agent-responses"),
            data_dir: dirs.as_ref().map_or_else(
                || std::env::temp_dir().join("rigel"),
                |d| d.data_local_dir().to_owned(),
            ),
            user_policy: directories::BaseDirs::new()
                .map(|b| b.home_dir().join(".config/rigel/agent-policy.toml")),
            request_timeout: Duration::from_secs(30),
            max_cache_bytes: 512 * 1024 * 1024,
            trusted_roots: Vec::new(),
            create_root: None,
            create_in_home: false,
            project_root: None,
            allow_agent_writes: false,
            profile: ToolProfile::All,
        }
    }

    /// Trust level for the collection at `root`: `Full` only when it is, or
    /// sits under, a configured trusted root.
    pub fn trust_for(&self, root: &Path) -> Trust {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        let trusted = self.trusted_roots.iter().any(|t| {
            let t = std::fs::canonicalize(t).unwrap_or_else(|_| t.clone());
            root.starts_with(t)
        });
        if trusted {
            Trust::Full
        } else {
            Trust::Restricted
        }
    }
}

#[derive(Clone)]
struct Entry {
    r: ResponseRef,
    redactor: Redactor,
}

#[derive(Default)]
struct Store {
    map: HashMap<String, Entry>,
    order: VecDeque<String>,
    counter: u64,
}

struct Inner {
    cfg: McpConfig,
    /// The collections served now: `cfg.collections` at start, replaced when `create_project`
    /// switches a project-less session to the new project.
    collections: std::sync::RwLock<Vec<PathBuf>>,
    http: HttpClient,
    tokens: TokenCache,
    cache: ResponseCache,
    store: Mutex<Store>,
    limiter: Arc<Mutex<RateLimiter>>,
    audit: Audit,
    /// Random id of this MCP session (one `RigelMcp` per session).
    session: String,
    /// Places each served collection used when the session started: HTTP origins (the hosts a
    /// send may go to besides `allowed_hosts`) and connection endpoints, kept apart.
    baseline: BTreeMap<PathBuf, SessionHosts>,
    /// Fixtures `start_fixtures` started for this session (ADR 0048).
    fixtures: crate::fixtures::SessionFixtures,
}

/// The places a collection used when the session started, kept apart by kind so a database
/// or broker cannot borrow an API's host:port, nor an HTTP send a database's (RIGEL-AUDIT-082).
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionHosts {
    /// HTTP origins: saved HTTP/GraphQL request URLs, their OAuth 2.0 endpoints and
    /// environment values that are `http`/`https` URLs.
    pub(crate) http: Vec<Origin>,
    /// Connection endpoints: saved connections, non-HTTP items' addresses, brokers saved on
    /// items, and environment values that are URLs of any other scheme.
    pub(crate) endpoints: Vec<Origin>,
}

/// Add `o` to `set` unless an origin equal to it is already there.
fn add_origin(set: &mut Vec<Origin>, o: Option<Origin>) {
    if let Some(o) = o
        && !set.iter().any(|x| x.same_origin(&o))
    {
        set.push(o);
    }
}

/// The Rigel MCP server (cheap to clone; one per session).
#[derive(Clone)]
pub struct RigelMcp {
    inner: Arc<Inner>,
    tool_router: ToolRouter<Self>,
}

// ---------------------------------------------------------------------------
// Tool arguments
// ---------------------------------------------------------------------------

/// Arguments for tools that only need a collection.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CollectionArgs {
    /// Collection name or path (optional when only one is served).
    pub collection: Option<String>,
}

/// Arguments for `describe_request`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DescribeArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Request path from `list_requests` (preferred).
    pub path: Option<String>,
    /// Request name (when the path is not known).
    pub name: Option<String>,
    /// Environment to preview the policy decision for.
    pub env: Option<String>,
}

/// Arguments for `run_request`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RunRequestArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Request path from `list_requests` (preferred).
    pub path: Option<String>,
    /// Request name (when the path is not known).
    pub name: Option<String>,
    /// Environment name.
    pub env: Option<String>,
    /// Variable overrides, e.g. {"user_id": "42"}.
    pub vars: Option<BTreeMap<String, String>>,
    /// Timeout in milliseconds.
    pub timeout: Option<u64>,
}

/// Arguments for `send_request`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SendRequestArgs {
    /// Collection name or path (its environments, variables and auth are used).
    pub collection: Option<String>,
    /// HTTP method (`GET`, `POST`, ...).
    pub method: String,
    /// URL; may use `{{variables}}` of the environment.
    pub url: String,
    /// Request headers; values may use `{{variables}}`.
    pub headers: Option<BTreeMap<String, String>>,
    /// Request body text (sent as JSON when it parses as JSON and no content type is set).
    pub body: Option<String>,
    /// Environment name.
    pub env: Option<String>,
    /// Variable overrides, e.g. {"user_id": "42"}.
    pub vars: Option<BTreeMap<String, String>>,
    /// Timeout in milliseconds.
    pub timeout: Option<u64>,
}

/// Arguments for `delete_item`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DeleteItemArgs {
    /// Collection name or path (as for create_item).
    pub collection: Option<String>,
    /// A request, manual step or test file (`*.req.toml`, `*.manual.toml`) or a folder,
    /// relative to the collection (see project_overview).
    pub path: String,
}

/// Arguments for `get_response`. Give exactly one of the selectors.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct GetResponseArgs {
    /// Handle returned by `run_request`.
    pub response_id: String,
    /// JSONPath subset: `$.a.b[0]`, `$.items[*].id`, `$..name`, `$.xs[-1]`, `$.xs[0:5]`.
    pub jsonpath: Option<String>,
    /// Byte range of the body: `START-END` (inclusive) or `START+LENGTH`.
    pub range: Option<String>,
    /// Return all response headers (secrets masked).
    pub headers: Option<bool>,
    /// Regex; returns matching lines with line numbers.
    pub grep: Option<String>,
}

/// Arguments for `run_collection`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RunCollectionArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Folder (path or name) or a single request to run; whole collection if omitted.
    pub folder: Option<String>,
    /// Environment name.
    pub env: Option<String>,
    /// Iterations (default 1).
    pub iterations: Option<u32>,
    /// Variable overrides.
    pub vars: Option<BTreeMap<String, String>>,
}

/// Arguments for `history`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct HistoryArgs {
    /// How many calls to return (default 10, max 100).
    pub limit: Option<usize>,
    /// Include calls from other sessions (default: only this session).
    pub all_agents: Option<bool>,
}

/// Arguments for `create_item`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CreateItemArgs {
    /// Collection: a served collection's name or path, or a collection folder relative to the
    /// project root (e.g. `collections/orders`). Optional when only one is served.
    pub collection: Option<String>,
    /// Folder inside the collection, `/`-separated (`checkout` or `checkout/happy-path`);
    /// created when missing. Omit for the collection root.
    pub folder: Option<String>,
    /// File name without `.req.toml` (default: the item's name, slugified).
    pub file: Option<String>,
    /// The item file as TOML text (see the guide `rigel://docs/file-format`). Give this or `item`.
    pub toml: Option<String>,
    /// The item as a JSON object with the same keys as the TOML file. Give this or `toml`.
    pub item: Option<Value>,
}

/// Arguments for `create_connection`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CreateConnectionArgs {
    /// Collection of the project (as for create_item; optional when only one is served).
    pub collection: Option<String>,
    /// Connection name: letters, digits, `-` and `_`. Items use it as `connection = "<name>"`.
    pub name: String,
    /// Kind: postgres, mysql, mariadb, sqlite, mssql, mongodb, redis, dynamodb (databases);
    /// amqp, kafka, mqtt, nats, redis, sqs, sns, pubsub, servicebus, smtp (messaging);
    /// s3, minio, r2, gcs (storage); loki, elasticsearch, opensearch, jaeger, tempo
    /// (observability).
    pub kind: String,
    /// `databases`, `messaging`, `storage` or `observability`. Only needed for `redis`, which
    /// is both a database and a messaging kind.
    pub family: Option<String>,
    /// The file's other keys as a JSON object, e.g. {"host": "{{orders_db_host}}", "port": 5432,
    /// "database": "orders", "user_var": "ORDERS_DB_USER", "password_var": "ORDERS_DB_PASSWORD"}.
    /// Credentials only as `*_var` names (the user stores the values); never a password,
    /// token or key, never a password inside a URL. `allow_writes` is refused.
    pub settings: Option<Value>,
    /// Environments the connection exists in (default: every environment).
    pub environments: Option<Vec<String>>,
    /// Overwrite an existing connection of this name (default false).
    pub replace: Option<bool>,
}

/// Arguments for `test_connection`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct TestConnectionArgs {
    /// Collection of the project (optional when only one is served).
    pub collection: Option<String>,
    /// Connection name (from project_overview).
    pub name: String,
    /// Environment whose variables and secrets fill the connection (default: the selected one).
    pub env: Option<String>,
    /// Only when the name exists in two folders (`databases` and `messaging` for redis).
    pub family: Option<String>,
}

/// Arguments for `update_item`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct UpdateItemArgs {
    /// Collection (as for create_item).
    pub collection: Option<String>,
    /// Item path inside the collection, e.g. `checkout/01-login.req.toml`.
    pub path: String,
    /// The whole new item file as TOML text. Give this or `item`.
    pub toml: Option<String>,
    /// The whole new item as a JSON object. Give this or `toml`.
    pub item: Option<Value>,
}

/// Arguments for `create_cross_test`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CrossTestArgs {
    /// Collection (as for create_item).
    pub collection: Option<String>,
    /// New folder for the test inside the collection, e.g. `checkout-flow`.
    pub folder: String,
    /// Display name of the test folder (default: the folder name).
    pub name: Option<String>,
    /// Ordered steps. Values saved by a step (`save`) are `{{var}}` in later steps.
    pub steps: Vec<crate::authoring::Step>,
    /// Validation links (as for create_test_case): written into every step, so the whole
    /// flow verifies the requirements.
    pub validation: Option<ValidationArg>,
    /// Position of the test folder among its siblings (see set_folder_order).
    pub folder_order: Option<u32>,
}

/// Arguments for `set_folder_order`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SetFolderOrderArgs {
    /// Collection (as for create_item).
    pub collection: Option<String>,
    /// Folder inside the collection, `/`-separated; created when missing.
    pub folder: String,
    /// Position among its siblings: folders and items run in ascending order, ties by name.
    /// Use 1, 2, 3 for IQ, OQ, PQ.
    pub order: u32,
}

/// Arguments for `set_env_var`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SetEnvVarArgs {
    /// Collection of the project (as for create_item).
    pub collection: Option<String>,
    /// Environment name, e.g. `local` or `qa` (created when missing). Production is refused.
    pub env: String,
    /// Variable name, used in items as `{{key}}`. Names that look like secrets are refused.
    pub key: String,
    /// Plain, non-secret value (a URL, an id, a region). Never a password, token or key.
    pub value: String,
    /// What it is for (optional; shown in the variables editor).
    pub description: Option<String>,
}

/// Arguments for `create_project`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CreateProjectArgs {
    /// Folder for the project: the folder the server was started in (default) or a folder
    /// inside it, e.g. `qa`. Never outside it. When the server was started in the home folder,
    /// `dir` is required (a relative path such as `work/orders-validation`, no `..`, no hidden
    /// folders) and the user confirms in the client before anything is written.
    pub dir: Option<String>,
    /// Project name (default: the folder name).
    pub name: Option<String>,
    /// Address of the system under test, e.g. `http://localhost:3000` (the `base_url` of the
    /// `local` environment). Never put credentials in it.
    pub base_url: Option<String>,
    /// Name of the first, empty collection (default `tests`).
    pub collection: Option<String>,
}

/// Arguments for `start_fixtures`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct FixturesArgs {
    /// Collection (as for create_item).
    pub collection: Option<String>,
    /// Folder whose `[[fixtures]]` start (with those of the folders above and below it);
    /// omit for every fixture of the collection.
    pub folder: Option<String>,
}

/// Arguments for `validation_guide`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ValidationGuideArgs {
    /// databricks, aws, snowflake, postgres or mysql. Omit for the general guide.
    pub platform: Option<String>,
    /// What the system does, in the user's words (optional).
    pub system: Option<String>,
}

/// Arguments for `validate`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ValidateArgs {
    /// Collection whose project to check (optional when only one is served).
    pub collection: Option<String>,
    /// File or folder relative to the project root (default: the whole project).
    pub path: Option<String>,
}

/// Arguments for `run`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RunArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Item or folder path inside the collection (or its name); whole collection if omitted.
    pub path: Option<String>,
    /// Environment name (default: the project's selected one).
    pub env: Option<String>,
    /// Variable overrides (literal values).
    pub vars: Option<BTreeMap<String, String>>,
}

/// Arguments for `summarize`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SummarizeArgs {
    /// Collection name or path (optional when only one is served).
    pub collection: Option<String>,
    /// Folder or item path inside the collection (default: the whole collection).
    pub path: Option<String>,
}

/// Arguments for `prove`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ProveArgs {
    /// Collection name or path.
    pub collection: Option<String>,
    /// Folder or item path inside the collection (default: the whole collection).
    pub path: Option<String>,
    /// Environment name (default: the project's selected one). Production is refused.
    pub env: Option<String>,
    /// Faults tried at most (default 40, at most 100); each is one run.
    pub max_faults: Option<usize>,
}

/// Arguments for `coverage`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CoverageArgs {
    /// Collection whose project to report on (optional when only one is served).
    pub collection: Option<String>,
}

/// Arguments for `add_requirement`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct AddRequirementArgs {
    /// Collection (any served one; the requirements file is at the project root).
    pub collection: Option<String>,
    /// Requirement id, unique in the project (default: the next free `REQ-###`).
    pub id: Option<String>,
    /// What the system must do, in one testable sentence.
    pub text: String,
    /// Risk of failure: `low`, `medium` or `high` (required).
    pub risk: String,
    /// Where it comes from (a URS section, a ticket); free text.
    pub source: Option<String>,
}

/// Arguments for `update_requirement`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct UpdateRequirementArgs {
    /// Collection (as for add_requirement).
    pub collection: Option<String>,
    /// Id of the requirement to change.
    pub id: String,
    /// New text.
    pub text: Option<String>,
    /// New risk: `low`, `medium` or `high`.
    pub risk: Option<String>,
    /// New source (empty string clears it).
    pub source: Option<String>,
}

/// The `validation` table of a test case.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ValidationArg {
    /// Requirement ids this test verifies (at least one; each must exist).
    pub verifies: Vec<String>,
    /// `IQ` (installed/configured), `OQ` (works as specified) or `PQ` (works at real volume).
    pub phase: String,
    /// What a pass looks like, in plain English.
    pub expected: String,
    /// Risk of the test itself: `low`, `medium` or `high` (optional).
    pub risk: Option<String>,
}

/// Arguments for `create_test_case`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CreateTestCaseArgs {
    /// Collection (as for create_item).
    pub collection: Option<String>,
    /// Folder inside the collection, `/`-separated; created when missing.
    pub folder: Option<String>,
    /// File name without extension (default: the item's name, slugified).
    pub file: Option<String>,
    /// Manual step: its display name (required with `instructions`).
    pub name: Option<String>,
    /// Manual step: the steps a person follows. Give this, or `toml`/`item`.
    pub instructions: Option<String>,
    /// Automated test: the item as TOML text, without a [validation] table. Give this or `item`.
    pub toml: Option<String>,
    /// Automated test: the item as a JSON object. Give this or `toml`.
    pub item: Option<Value>,
    /// The links to requirements; required.
    pub validation: ValidationArg,
    /// Position of `folder` among its siblings (see set_folder_order); IQ 1, OQ 2, PQ 3.
    pub folder_order: Option<u32>,
    /// Run position of this item inside its folder (`seq`): items run in ascending order, ties
    /// by name. Default: after everything already in the folder (creation order is run order).
    /// Give a number to place a step earlier, or to leave gaps (10, 20, 30).
    pub seq: Option<u32>,
}

/// Arguments for `run_protocol`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RunProtocolArgs {
    /// Collection of the project (as for create_item).
    pub collection: Option<String>,
    /// Environment to run in (required). A production environment stays read-only.
    pub env: String,
    /// Name of the person responsible for this run (required); it goes into the evidence next
    /// to the MCP client that executed it.
    pub tester: String,
    /// Only items below this folder (relative to the project root).
    pub folder: Option<String>,
}

/// Arguments for `verify_evidence`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct VerifyEvidenceArgs {
    /// Collection of the project (as for create_item).
    pub collection: Option<String>,
    /// Evidence folder, relative to the project root (as returned by run_protocol) or absolute
    /// inside the project.
    pub evidence: String,
}

/// Arguments for `render_report`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct RenderReportArgs {
    /// Collection of the project (as for create_item).
    pub collection: Option<String>,
    /// Evidence folder, relative to the project root (as returned by run_protocol) or absolute
    /// inside the project.
    pub evidence: String,
    /// A Typst template under the project's `reports/` folder (`reports/<name>.typ`); omit
    /// for the built-in report.
    pub template: Option<String>,
    /// Write PDF/A-2b (archival).
    #[serde(default)]
    pub pdfa: bool,
}

/// Human confirmation prompt shape.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Approval {
    /// Approve sending this request.
    pub approve: bool,
}
rmcp::elicit_safe!(Approval);

// ---------------------------------------------------------------------------
// Call bookkeeping
// ---------------------------------------------------------------------------

/// Record one more step of a call's decision in the audit log.
fn note_decision(call: &mut Call, step: &str) {
    if call.decision == "allow" {
        call.decision = step.to_owned();
    } else {
        call.decision = format!("{}; {step}", call.decision);
    }
}

/// Extra checks on every redirect hop of a send.
struct HopRules<'a> {
    /// One-off request: the origins the project used when the session started.
    baseline: Option<&'a [Origin]>,
    /// The project's governance policy, judging every hop (RIGEL-AUDIT-101).
    governance: Option<&'a rigel_policy::PolicyGuard>,
}

/// Everything `send_one` needs to send one request.
struct SendOne<'a> {
    root: &'a Path,
    anc: &'a [&'a Folder],
    req: &'a Request,
    env: Option<&'a str>,
    agent_vars: BTreeMap<String, String>,
    timeout: Option<u64>,
    /// Not a saved file: the request came from the agent in this call.
    one_off: bool,
}

/// Refuse a one-off request that still has a `{{name}}` no scope defines: the error names
/// the variable (the engine would send the literal text).
fn unresolved_variables(p: &PreparedRequest, env: Option<&str>) -> Result<(), String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"\{\{\s*([A-Za-z_][A-Za-z0-9_.\-]*)\s*\}\}").expect("static regex")
    });
    let mut text = format!("{} {}", p.method, p.url);
    for h in &p.headers {
        text.push('\n');
        text.push_str(&h.key);
        text.push(' ');
        text.push_str(&h.value);
    }
    if let PreparedBody::Bytes(b) = &p.body {
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(b));
    }
    if let Some(m) = re.captures(&text) {
        return Err(format!(
            "variable `{}` is not defined in environment `{}`: set it in the environment or \
             pass it in `vars`",
            &m[1],
            env.unwrap_or("none")
        ));
    }
    Ok(())
}

struct Call {
    tool: &'static str,
    request: Option<String>,
    env: Option<String>,
    status: Option<u16>,
    decision: String,
    redactor: Redactor,
}

impl Call {
    fn new(tool: &'static str) -> Self {
        Self {
            tool,
            request: None,
            env: None,
            status: None,
            decision: "allow".into(),
            redactor: Redactor::new(),
        }
    }
}

/// Client name, version and self-reported title from the `initialize` handshake.
fn client_identity(peer: &Peer<RoleServer>) -> (String, String, Option<String>) {
    peer.peer_info().map_or_else(
        || ("unknown".into(), String::new(), None),
        |i| {
            (
                i.client_info.name.clone(),
                i.client_info.version.clone(),
                i.client_info.title.clone(),
            )
        },
    )
}

/// Error text for a collection load. TOML parse errors quote the offending
/// source line, which may be an unquoted secret, so only `path:line:col` is
/// reported.
fn fs_error_text(e: &FsError) -> String {
    match e {
        FsError::Parse { path, source } => {
            let at = source.span().and_then(|sp| {
                let text = std::fs::read_to_string(path).ok()?;
                let before = text.get(..sp.start)?;
                let line = before.matches('\n').count() + 1;
                let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
                Some(format!("{line}:{col}"))
            });
            format!(
                "{}:{}: invalid TOML (details withheld: the file may contain secrets)",
                path.display(),
                at.unwrap_or_else(|| "?".into())
            )
        }
        other => other.to_string(),
    }
}

/// Resolve a request URL the way `prepare` does (scheme defaulting included).
fn resolve_url(raw: &str, vars: &VariableScopes) -> String {
    let u = interpolate(raw.trim(), vars);
    if u.contains("://") {
        u
    } else {
        format!("http://{u}")
    }
}

/// Reject agent variables that could be re-expanded into secrets.
fn check_agent_vars(vars: &BTreeMap<String, String>) -> Result<(), String> {
    for (k, v) in vars {
        if k.contains("{{") || v.contains("{{") {
            return Err(format!(
                "variable {k:?}: agent-supplied values are literal and may not contain `{{{{`"
            ));
        }
    }
    Ok(())
}

fn ref_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\{\{\s*([^{}\s]+)\s*\}\}").expect("static regex"))
}

fn strings_of(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings_of(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings_of(x, out)),
        _ => {}
    }
}

/// Variables an auth configuration depends on, transitively through the
/// saved variable values.
fn auth_var_closure(auths: &[&Auth], saved: &VariableScopes) -> BTreeSet<String> {
    let mut strs = vec![];
    for a in auths {
        if let Ok(v) = serde_json::to_value(a) {
            strings_of(&v, &mut strs);
        }
    }
    let mut seen = BTreeSet::new();
    let mut work: Vec<String> = vec![];
    let push_refs = |text: &str, work: &mut Vec<String>| {
        for c in ref_re().captures_iter(text) {
            work.push(c[1].to_owned());
        }
    };
    for t in &strs {
        push_refs(t, &mut work);
    }
    while let Some(name) = work.pop() {
        if seen.len() > 1000 || !seen.insert(name.clone()) {
            continue;
        }
        if let Some(val) = saved.resolve(&name) {
            push_refs(val, &mut work);
        }
    }
    seen
}

/// Agent variables may not steer anything the auth configuration uses
/// (token endpoints, credentials).
fn check_auth_overrides(
    auths: &[&Auth],
    saved: &VariableScopes,
    agent: &BTreeMap<String, String>,
) -> Result<(), String> {
    if agent.is_empty() {
        return Ok(());
    }
    let used = auth_var_closure(auths, saved);
    for k in agent.keys() {
        if used.contains(k) {
            return Err(format!(
                "variable {k:?} is used by the request's auth configuration and cannot be \
                 overridden by the agent"
            ));
        }
    }
    Ok(())
}

/// URLs an auth flow would contact (OAuth 2.0 endpoints).
fn auth_urls(auth: &Auth) -> Vec<String> {
    match auth {
        Auth::OAuth2(o) => {
            let mut v = vec![o.token_url.clone()];
            v.extend(o.auth_url.clone());
            v.extend(o.device_auth_url.clone());
            v.retain(|u| !u.trim().is_empty());
            v
        }
        _ => vec![],
    }
}

/// Does the key name suggest a credential?
fn is_secret_key(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    [
        "secret",
        "password",
        "passwd",
        "pwd",
        "token",
        "apikey",
        "api_key",
        "api-key",
        "access_key",
        "private",
        "credential",
        "auth",
        "session",
        "signature",
        "bearer",
        "jwt",
        "cookie",
    ]
    .iter()
    .any(|p| l.contains(p))
        || l == "sig"
        || l == "key"
}

fn literal(v: &str) -> bool {
    !v.is_empty() && !v.contains("{{")
}

/// Mask literal credentials in a URL (userinfo password, secret-named query
/// values). `{{refs}}` are kept.
fn redact_url(url: &str) -> String {
    static USERINFO: OnceLock<regex::Regex> = OnceLock::new();
    static QUERY: OnceLock<regex::Regex> = OnceLock::new();
    let ui = USERINFO.get_or_init(|| {
        regex::Regex::new(r"(?P<a>://[^/:@\s]*):(?P<p>[^/@\s]*)@").expect("static regex")
    });
    let q = QUERY.get_or_init(|| {
        regex::Regex::new(r"(?P<a>[?&;])(?P<k>[^=&#\s]+)=(?P<v>[^&#\s]*)").expect("static regex")
    });
    let out = ui.replace_all(url, |c: &regex::Captures| {
        if literal(&c["p"]) {
            format!("{}:[REDACTED]@", &c["a"])
        } else {
            c[0].to_owned()
        }
    });
    q.replace_all(&out, |c: &regex::Captures| {
        if is_secret_key(&c["k"]) && literal(&c["v"]) {
            format!("{}{}=[REDACTED]", &c["a"], &c["k"])
        } else {
            c[0].to_owned()
        }
    })
    .into_owned()
}

/// Mask literal values of secret-named fields in a body text.
fn redact_body_text(text: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(?P<k>"?[\w.\-]*(?:secret|passw(?:or)?d|pwd|token|api[_-]?key|credential|signature|private[_-]?key|auth)[\w.\-]*"?\s*[:=]\s*)(?P<v>"(?:[^"\\]|\\.)*"|[^\s,&}\]]+)"#,
        )
        .expect("static regex")
    });
    re.replace_all(text, |c: &regex::Captures| {
        if c["v"].contains("{{") {
            c[0].to_owned()
        } else {
            format!("{}\"[REDACTED]\"", &c["k"])
        }
    })
    .into_owned()
}

fn is_secret_field(ty: &str, field: &str) -> bool {
    if field.ends_with("_url") || field.ends_with("_uri") {
        return false;
    }
    if ty == "api_key" {
        return field == "value";
    }
    field == "key"
        || field == "access_key"
        || ["secret", "password", "token", "private_key"]
            .iter()
            .any(|k| field.contains(k))
}

/// Literal secret strings in an auth configuration.
fn auth_secrets(auth: &Auth) -> Vec<String> {
    let Ok(Value::Object(o)) = serde_json::to_value(auth) else {
        return vec![];
    };
    let ty = o
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut out: Vec<String> = o
        .iter()
        .filter(|(k, _)| is_secret_field(&ty, k))
        .filter_map(|(_, v)| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty() && !s.contains("{{"))
        .collect();
    // Free-form extra parameters (OAuth 2.0) can carry assertions/secrets.
    if let Some(Value::Array(extra)) = o.get("extra_params") {
        for e in extra {
            if let Some(v) = e.get("value").and_then(Value::as_str)
                && literal(v)
            {
                out.push(v.to_owned());
            }
        }
    }
    out
}

/// `auth` with every secret field that is a literal replaced by a mask;
/// `{{refs}}` are kept.
fn auth_view(auth: &Auth) -> Value {
    let Ok(Value::Object(mut o)) = serde_json::to_value(auth) else {
        return json!({"type": "unknown"});
    };
    let ty = o
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if let Some(Value::Array(extra)) = o.get_mut("extra_params") {
        for e in extra {
            if let Some(v) = e.get_mut("value")
                && v.as_str().is_some_and(literal)
            {
                *v = json!("[REDACTED]");
            }
        }
    }
    for (k, v) in o.iter_mut() {
        if is_secret_field(&ty, k)
            && let Value::String(s) = v
            && !s.is_empty()
            && !s.contains("{{")
        {
            *v = json!("[REDACTED]");
        }
    }
    Value::Object(o)
}

fn secret_env_name(key: &str) -> String {
    let k: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("RIGEL_SECRET_{k}")
}

struct Scopes {
    vars: VariableScopes,
    /// Scopes without the agent's overrides (what the saved request means).
    saved_vars: VariableScopes,
    env: Option<Environment>,
    env_overrides: VarMap,
    /// The overrides connections resolve from: the environment's secrets only, never the
    /// agent's `vars` (an agent must not point a database or broker somewhere else).
    conn_overrides: VarMap,
    redactor: Redactor,
}

/// The environment a tool call uses: the one it names, else the one selected in the
/// collection's project (ADR 0030).
fn env_for(root: &Path, named: Option<&str>) -> Option<String> {
    named.map(str::to_owned).or_else(|| {
        rigel_model::project::context_for(root)
            .ok()?
            .selected_environment()
            .map(str::to_owned)
    })
}

/// The places a collection uses on disk now. HTTP origins: every saved HTTP request's URL
/// resolved in each environment and its OAuth 2.0 endpoints, and every environment value that
/// is an `http`/`https` URL. Connection endpoints: saved connections' hosts, non-HTTP items'
/// addresses, and every other environment value that is an absolute URL.
fn baseline_origins(root: &Path) -> SessionHosts {
    let Ok(c) = load_collection(root) else {
        return SessionHosts::default();
    };
    let mut out = SessionHosts::default();
    let ctx = rigel_model::project::context_for(root).ok();
    let mut scopes: Vec<VariableScopes> = vec![VariableScopes::default()];
    for shared in &c.environments {
        // With the personal overlay (`environments/.local/`), as sends see it.
        let e = ctx
            .as_ref()
            .and_then(|ctx| ctx.with_overlay(shared).ok())
            .unwrap_or_else(|| shared.clone());
        let mut v = VariableScopes::default();
        for var in e.variables.iter().filter(|v| v.enabled) {
            v.environment.insert(var.key.clone(), var.value.clone());
            let o = Origin::of_url(&var.value);
            let http = o
                .as_ref()
                .is_some_and(|o| matches!(o.scheme.as_deref(), Some("http" | "https")));
            add_origin(
                if http {
                    &mut out.http
                } else {
                    &mut out.endpoints
                },
                o,
            );
        }
        scopes.push(v);
    }
    for (anc, item) in c.flatten() {
        if !item.request.kind.is_http_like() {
            continue;
        }
        let eff_auth = Collection::effective_auth(&anc, &item.request);
        for sc in &scopes {
            add_origin(
                &mut out.http,
                Origin::of_url(&resolve_url(&script_view(&item.request).url, sc)),
            );
            // The saved OAuth endpoints (token, authorize, device) are hosts the project uses.
            for u in auth_urls(&auth::resolve(eff_auth, sc)) {
                add_origin(&mut out.http, Origin::of_url(&u));
            }
        }
    }
    // Non-HTTP items (WebSocket URL, gRPC target) and the saved connections' hosts: the
    // places a run may open a connection to with saved credentials (RIGEL-AUDIT-072).
    for (_, item) in c.flatten() {
        let r = &item.request;
        if r.kind.is_http_like() {
            continue;
        }
        for sc in &scopes {
            let mut resolved = r.clone();
            resolved.url = resolve_url(&r.url, sc);
            if let Some(w) = resolved.websocket.as_mut() {
                w.url = resolve_url(&w.url, sc);
            }
            if let Some(g) = resolved.grpc.as_mut() {
                g.target = resolve_url(&g.target, sc);
            }
            if let Some(u) = resolved.network_url() {
                add_origin(&mut out.endpoints, Origin::of_url(&endpoint_url(&u)));
            }
            // Brokers and addresses saved on the item itself (`[kafka] brokers`,
            // `[message] address`), which `network_url` does not cover.
            let inline = match (&r.kafka, &r.message) {
                (Some(k), _) => Some(("kafka", serde_json::to_value(k).ok())),
                (_, Some(m)) => Some((
                    m.source.split(':').next().unwrap_or_default(),
                    serde_json::to_value(m).ok(),
                )),
                _ => None,
            };
            if let Some((kind, Some(serde_json::Value::Object(mut m)))) = inline {
                for v in m.values_mut() {
                    if let serde_json::Value::String(s) = v {
                        *s = interpolate(s, sc);
                    }
                }
                for (h, port) in rigel_hubs::messages::inline_addresses(kind, &m) {
                    add_origin(
                        &mut out.endpoints,
                        Origin::of_url(&rigel_hubs::endpoints::connect_url(&h, port)),
                    );
                }
            }
        }
    }
    let (conns, _) = rigel_hubs::project_of(root);
    let mut dirs = vec![conns.join(rigel_db::config::DATABASES_DIR)];
    dirs.extend(rigel_model::connection::Family::ALL.map(|f| conns.join(f.dir())));
    for dir in dirs {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.extension().is_none_or(|x| x != "toml") {
                continue;
            }
            let Some(t) = std::fs::read_to_string(&p)
                .ok()
                .and_then(|s| s.parse::<toml::Table>().ok())
            else {
                continue;
            };
            let kind = t.get("kind").and_then(toml::Value::as_str).unwrap_or("");
            for sc in &scopes {
                let mut t = t.clone();
                rigel_model::connection::interpolate_table(&mut t, &|s| interpolate(s, sc));
                for (h, port) in rigel_hubs::endpoints::addresses(kind, &t) {
                    add_origin(
                        &mut out.endpoints,
                        Origin::of_url(&rigel_hubs::endpoints::connect_url(&h, port)),
                    );
                }
            }
        }
    }
    out
}

fn build_scopes(
    root: &Path,
    c: &Collection,
    env_name: Option<&str>,
    agent_vars: &BTreeMap<String, String>,
) -> Result<Scopes, String> {
    let env = match env_name {
        None => None,
        Some(n) => {
            let e = c.environment(n).ok_or_else(|| {
                let names: Vec<_> = c.environments.iter().map(|e| e.name.as_str()).collect();
                format!(
                    "no environment named {n:?} (available: {})",
                    names.join(", ")
                )
            })?;
            // Personal values (`environments/.local/`) overlay the shared file.
            Some(
                rigel_model::project::context_for(root)
                    .and_then(|ctx| ctx.with_overlay(e))
                    .map_err(|e| e.to_string())?,
            )
        }
    };
    let mut redactor = Redactor::new();
    let mut env_overrides = VarMap::new();
    if let Some(e) = &env {
        for v in e.variables.iter().filter(|v| v.secret && v.enabled) {
            if v.value.is_empty()
                && let Ok(val) = std::env::var(secret_env_name(&v.key))
            {
                env_overrides.insert(v.key.clone(), val);
            }
        }
    }
    let mut vars = VariableScopes {
        environment: env
            .iter()
            .flat_map(|e| &e.variables)
            .filter(|v| v.enabled)
            .map(|v| (v.key.clone(), v.value.clone()))
            .collect(),
        ..Default::default()
    };
    vars.environment.extend(env_overrides.clone());
    let saved_vars = vars.clone();
    let conn_overrides = env_overrides.clone();
    for (k, v) in agent_vars {
        env_overrides.insert(k.clone(), v.clone());
        vars.environment.insert(k.clone(), v.clone());
    }
    // Every secret variable's *effective* value is masked everywhere.
    for v in env.iter().flat_map(|e| &e.variables).filter(|v| v.secret) {
        if let Some(val) = vars.environment.get(&v.key) {
            redactor.add(val);
        }
    }
    // Literal credentials written into request/folder auth are secret too.
    fn walk(f: &Folder, vars: &VariableScopes, r: &mut Redactor) {
        r.extend(
            auth_secrets(&auth::resolve(&f.auth, vars))
                .iter()
                .map(String::as_str),
        );
        for it in &f.items {
            match it {
                Item::Folder(sub) => walk(sub, vars, r),
                Item::Request(ri) => r.extend(
                    auth_secrets(&auth::resolve(&ri.request.auth, vars))
                        .iter()
                        .map(String::as_str),
                ),
            }
        }
    }
    walk(&c.root, &vars, &mut redactor);
    Ok(Scopes {
        vars,
        saved_vars,
        env,
        env_overrides,
        conn_overrides,
        redactor,
    })
}

/// Resolve external secret references (`vault://...`) held by secret variables, putting
/// the values into the scopes, the run overrides and the redactor. Refused outright for
/// an untrusted collection. Returns the resolver when there was something to resolve.
async fn resolve_refs(
    scopes: &mut Scopes,
    trust: Trust,
) -> Result<Option<Arc<rigel_secrets::SecretsResolver>>, String> {
    let secret_keys = |vars: &[rigel_model::Variable]| -> Vec<String> {
        vars.iter()
            .filter(|v| v.secret && v.enabled)
            .map(|v| v.key.clone())
            .collect()
    };
    let env_keys = scopes
        .env
        .as_ref()
        .map(|e| secret_keys(&e.variables))
        .unwrap_or_default();
    // Only the saved value counts: an agent-supplied variable is never a reference.
    let pending = |keys: &[String], saved: &VarMap, now: &VarMap| -> Vec<(String, String)> {
        keys.iter()
            .filter_map(|k| {
                let v = saved.get(k)?;
                (rigel_model::is_reference(v) && now.get(k) == Some(v))
                    .then(|| (k.clone(), v.trim().to_owned()))
            })
            .collect()
    };
    let env = pending(
        &env_keys,
        &scopes.saved_vars.environment,
        &scopes.vars.environment,
    );
    if env.is_empty() {
        return Ok(None);
    }
    if trust == Trust::Restricted {
        return Err(
            "external secret references are not resolved: collection root is not trusted".into(),
        );
    }
    let resolver = Arc::new(
        rigel_secrets::SecretsResolver::new(rigel_secrets::Config::from_env())
            .map_err(|e| e.to_string())?,
    );
    for (key, reference) in &env {
        let v = resolver
            .get(reference)
            .await
            .map_err(|e| format!("secret variable `{key}`: cannot resolve `{reference}`: {e}"))?;
        scopes.redactor.add(&v);
        scopes.vars.environment.insert(key.clone(), v.clone());
        scopes.saved_vars.environment.insert(key.clone(), v.clone());
        scopes.conn_overrides.insert(key.clone(), v.clone());
        scopes.env_overrides.insert(key.clone(), v);
    }
    Ok(Some(resolver))
}

/// Run a (possibly non-`Send`) future on a blocking-pool thread.
async fn off_thread<T, F, Fut>(make: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + 'static,
{
    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || handle.block_on(make()))
        .await
        .map_err(|e| e.to_string())
}

fn json_text(v: &Value) -> String {
    v.to_string()
}

fn important_headers(h: &[rigel_script::Header]) -> Value {
    const KEEP: &[&str] = &[
        "content-type",
        "content-length",
        "content-encoding",
        "location",
        "retry-after",
        "etag",
        "last-modified",
        "cache-control",
        "link",
        "www-authenticate",
        "x-request-id",
        "request-id",
        "x-correlation-id",
    ];
    let mut m = serde_json::Map::new();
    for x in h {
        let k = x.key.to_ascii_lowercase();
        if KEEP.contains(&k.as_str()) || k.starts_with("x-ratelimit") || k == "ratelimit" {
            m.insert(k, json!(x.value));
        }
    }
    let cookies: Vec<String> = h
        .iter()
        .filter(|x| x.key.eq_ignore_ascii_case("set-cookie"))
        .filter_map(|x| x.value.split('=').next().map(str::to_owned))
        .collect();
    if !cookies.is_empty() {
        m.insert("set-cookie-names".into(), json!(cookies));
    }
    Value::Object(m)
}

fn text_of(r: Result<Value, String>) -> (String, bool) {
    match r {
        Ok(v) => (json_text(&v), false),
        // A structured refusal (authoring problems) is passed through as it is.
        Err(e) if e.starts_with('{') => match serde_json::from_str::<Value>(&e) {
            Ok(v) if v.get("error").is_some() => (json_text(&v), true),
            _ => (json_text(&json!({"error": e})), true),
        },
        Err(e) => (json_text(&json!({"error": e})), true),
    }
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

impl RigelMcp {
    /// Build a server.
    pub fn new(cfg: McpConfig) -> Self {
        Self::with_limiter(cfg, Arc::default())
    }

    /// Build a server sharing a rate limiter (one limiter per process, not
    /// per HTTP session).
    pub fn with_limiter(cfg: McpConfig, limiter: Arc<Mutex<RateLimiter>>) -> Self {
        let baseline = cfg
            .collections
            .iter()
            .map(|r| (r.clone(), baseline_origins(r)))
            .collect();
        let inner = Inner {
            baseline,
            fixtures: Default::default(),
            collections: std::sync::RwLock::new(cfg.collections.clone()),
            http: HttpClient::new(Some(cfg.request_timeout)),
            tokens: TokenCache::default(),
            cache: ResponseCache::new(cfg.cache_dir.clone(), cfg.max_cache_bytes),
            store: Mutex::new(Store::default()),
            limiter,
            audit: Audit::new(&cfg.data_dir),
            session: uuid::Uuid::new_v4().simple().to_string(),
            cfg,
        };
        Self {
            inner: Arc::new(inner),
            tool_router: Self::tool_router() + Self::freeze_router() + Self::verify_change_router(),
        }
    }

    /// Where the audit log is written.
    pub fn history_path(&self) -> &Path {
        self.inner.audit.path()
    }

    /// The collections served now.
    fn collections(&self) -> Vec<PathBuf> {
        self.inner
            .collections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// True until `create_project` (or the start-up folder) gives the session a project.
    fn no_project(&self) -> bool {
        self.inner.cfg.project_root.is_none()
            && self
                .inner
                .collections
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    fn no_collection_msg(&self) -> String {
        if self.inner.cfg.profile.allows("validation_guide") {
            format!("{NO_COLLECTION_BASE} validation_guide still works")
        } else {
            NO_COLLECTION_BASE.to_owned()
        }
    }

    fn resolve_root(&self, name: Option<&str>) -> Result<PathBuf, String> {
        let cols = &self.collections();
        match (name, cols.len()) {
            (_, 0) if self.inner.cfg.project_root.is_some() => Err(self.no_collection_msg()),
            (_, 0) => Err(NO_PROJECT.into()),
            (None, 1) => Ok(cols[0].clone()),
            (None, _) => Err(format!(
                "several collections are served; pass `collection` (one of: {})",
                self.collection_labels().join(", ")
            )),
            (Some(n), _) => cols
                .iter()
                .find(|p| {
                    p.to_string_lossy() == n
                        || p.file_name().is_some_and(|f| f.to_string_lossy() == n)
                        || collection_name(p).as_deref() == Some(n)
                })
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "unknown collection {n:?} (available: {})",
                        self.collection_labels().join(", ")
                    )
                }),
        }
    }

    fn collection_labels(&self) -> Vec<String> {
        self.inner
            .cfg
            .collections
            .iter()
            .map(|p| collection_name(p).unwrap_or_else(|| p.display().to_string()))
            .collect()
    }

    async fn load(&self, root: &Path) -> Result<Collection, String> {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || load_collection(&root).map_err(|e| fs_error_text(&e)))
            .await
            .map_err(|e| e.to_string())?
    }

    /// The governance policy of `root`: `RIGEL_POLICY` and a trusted `.rigel/policy.toml`.
    async fn governance(&self, root: &Path) -> Result<Option<Arc<rigel_policy::Policy>>, String> {
        let r = root.to_path_buf();
        Ok(tokio::task::spawn_blocking(move || load_governance(&r))
            .await
            .map_err(|e| e.to_string())??
            .map(Arc::new))
    }

    async fn policy(&self, root: &Path) -> Result<EffectivePolicy, String> {
        let paths = crate::policy::policy_paths(
            root,
            self.inner.cfg.project_root.as_deref(),
            self.inner.cfg.user_policy.as_deref(),
        );
        tokio::task::spawn_blocking(move || {
            let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
            EffectivePolicy::load(&refs)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    fn take_rate(&self, policy: &EffectivePolicy, n: usize) -> Result<(), String> {
        if let Some(limit) = policy.rate_limit_per_minute {
            let mut l = self.inner.limiter.lock().unwrap_or_else(|e| e.into_inner());
            l.take(limit, n).map_err(|wait| {
                format!("rate limit of {limit} requests/minute exceeded; retry in ~{wait}s")
            })?;
        }
        Ok(())
    }

    /// Turn a policy decision into proceed/refuse, asking the human on `Confirm`.
    async fn enforce(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        decision: Decision,
    ) -> Result<(), String> {
        match decision {
            Decision::Allow => Ok(()),
            Decision::Deny(r) => {
                call.decision = format!("deny: {r}");
                Err(format!("blocked by agent policy: {r}"))
            }
            Decision::Confirm(prompt) => match peer.elicit::<Approval>(prompt).await {
                Ok(Some(a)) if a.approve => {
                    call.decision = "confirm: approved".into();
                    Ok(())
                }
                Ok(_) | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
                    call.decision = "confirm: declined".into();
                    Err("the human declined this request".into())
                }
                Err(_) => {
                    call.decision = "confirm: unavailable".into();
                    Err(
                        "this request needs human confirmation, but the client does not \
                         support elicitation; refused"
                            .into(),
                    )
                }
            },
        }
    }

    /// Ask the person before the agent changes data (MCP elicitation), unless they set
    /// `--allow-agent-writes`. In a production environment the person is always asked, flag
    /// or not (RIGEL-AUDIT-004). Refuses when the client cannot ask; audit-logs the decision.
    async fn approve_writes(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        actions: &[WriteAction],
        env: Option<&str>,
        production: bool,
        scope: &str,
    ) -> Result<(), String> {
        if actions.is_empty() {
            return Ok(());
        }
        if self.inner.cfg.allow_agent_writes && !production {
            note_decision(call, "allow: agent writes (--allow-agent-writes)");
            return Ok(());
        }
        let (client, _, _) = client_identity(peer);
        let prompt = call
            .redactor
            .mask(&writes::prompt(actions, env, &client, scope))
            .into_owned();
        match peer.elicit::<Approval>(prompt).await {
            Ok(Some(a)) if a.approve => {
                note_decision(call, "confirm: agent write approved");
                Ok(())
            }
            Ok(_) | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
                note_decision(call, "confirm: agent write declined");
                Err("the user declined this data-changing action; nothing was sent".into())
            }
            Err(_) if production => {
                note_decision(
                    call,
                    "deny: production write needs approval (client cannot ask)",
                );
                Err(
                    "this action changes data in a production environment, which always \
                     needs the user's approval in the chat (`--allow-agent-writes` does not \
                     cover production), but this client does not support elicitation, so it \
                     cannot ask; nothing was sent."
                        .into(),
                )
            }
            Err(_) => {
                note_decision(call, "deny: agent write needs approval (client cannot ask)");
                Err(
                    "this action changes data and needs the user's approval, but this client \
                     does not support elicitation, so it cannot ask; nothing was sent. The \
                     user can allow agent writes for this server by adding \
                     `--allow-agent-writes` to the MCP server arguments themselves (for \
                     example `rigel mcp install --client <client> --allow-agent-writes \
                     --write`). Writes in a production environment still ask every time."
                        .into(),
                )
            }
        }
    }

    /// Mask, size, audit and wrap a tool result.
    async fn finish(
        &self,
        peer: &Peer<RoleServer>,
        started: Instant,
        call: Call,
        result: Result<Value, String>,
    ) -> CallToolResult {
        let (text, is_err) = text_of(result);
        let text = call.redactor.mask(&text).into_owned();
        let hard = match self.policy_cap().await {
            Some(c) => c.max(512) + ENVELOPE_SLACK,
            None => HARD_RESULT_BYTES,
        };
        let text = if text.len() > hard {
            json_text(&json!({
                "truncated": true,
                "original_bytes": text.len(),
                "note": "result exceeded the size cap; use get_response with jsonpath/grep/range or narrow the request",
                "head": shape::head(&text, hard / 2),
            }))
        } else {
            text
        };
        let error = is_err.then(|| text.chars().take(300).collect::<String>());
        let (client, client_version, label) = client_identity(peer);
        self.inner
            .audit
            .append(&AuditEntry {
                ts_ms: now_ms(),
                client,
                client_version,
                session: self.inner.session.clone(),
                label,
                tool: call.tool.into(),
                request: call.request,
                env: call.env,
                status: call.status,
                duration_ms: started.elapsed().as_millis() as u64,
                bytes_returned: text.len(),
                decision: call.decision,
                error,
            })
            .await;
        if is_err {
            CallToolResult::error(vec![ContentBlock::text(text)])
        } else {
            CallToolResult::success(vec![ContentBlock::text(text)])
        }
    }

    fn find_request<'a>(
        c: &'a Collection,
        path: Option<&str>,
        name: Option<&str>,
    ) -> Result<(Vec<&'a Folder>, &'a rigel_model::RequestItem), String> {
        let flat = c.flatten();
        let matches: Vec<_> = flat
            .into_iter()
            .filter(|(_, it)| match (path, name) {
                (Some(p), _) => it.path == p,
                (None, Some(n)) => it.request.name == n,
                _ => false,
            })
            .collect();
        match matches.len() {
            1 => Ok(matches.into_iter().next().ok_or("unreachable")?),
            0 if path.is_none() && name.is_none() => Err("pass `path` or `name`".into()),
            0 => Err("no such request; call list_requests".into()),
            _ => Err(format!(
                "name is ambiguous; use one of these paths: {}",
                matches
                    .iter()
                    .map(|(_, i)| i.path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

fn collection_name(root: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct M {
        name: String,
    }
    let text = std::fs::read_to_string(root.join(rigel_model::fs::COLLECTION_FILE)).ok()?;
    toml::from_str::<M>(&text).ok().map(|m| m.name)
}

fn tree(f: &Folder) -> Value {
    let items: Vec<Value> = f
        .items
        .iter()
        .map(|i| match i {
            Item::Folder(sub) => tree(sub),
            Item::Request(r) => json!({
                "name": r.request.name,
                "method": r.request.method.to_uppercase(),
                "url": redact_url(&r.request.url),
                "path": r.path,
            }),
        })
        .collect();
    json!({"folder": f.name, "items": items})
}

fn mask_kv(key: &str, value: &str) -> String {
    if is_secret_key(key) && literal(value) {
        "[REDACTED]".to_owned()
    } else {
        value.to_owned()
    }
}

fn describe(req: &Request, auth: &Auth, path: &str) -> Value {
    let headers: Vec<Value> = req
        .headers
        .iter()
        .map(|h| {
            let v = if is_sensitive_header(&h.key) && !h.value.contains("{{") && !h.value.is_empty()
            {
                "[REDACTED]".to_owned()
            } else {
                h.value.clone()
            };
            json!({"key": h.key, "value": v, "enabled": h.enabled})
        })
        .collect();
    let body = match &req.body {
        Body::None => json!({"type": "none"}),
        Body::Raw { text, .. } => {
            json!({"type": "raw", "text": shape::head(&redact_body_text(text), 2000)})
        }
        Body::Json { text } => {
            json!({"type": "json", "text": shape::head(&redact_body_text(text), 2000)})
        }
        other => {
            json!({"type": format!("{other:?}").split(['{', '(', ' ']).next().unwrap_or("other").to_lowercase()})
        }
    };
    json!({
        "path": path,
        "name": req.name,
        "method": req.method.to_uppercase(),
        "url": redact_url(&req.url),
        "params": req.params.iter().map(|p| json!({"key": p.key, "value": mask_kv(&p.key, &p.value), "enabled": p.enabled})).collect::<Vec<_>>(),
        "path_vars": req.path_vars.iter().map(|p| json!({"key": p.key, "value": mask_kv(&p.key, &p.value)})).collect::<Vec<_>>(),
        "headers": headers,
        "body": body,
        "auth": auth_view(auth),
        "has_pre_request_script": req.scripts.pre_request.is_some(),
        "has_tests": req.scripts.tests.is_some(),
        "docs": req.docs.as_deref().map(|d| shape::head(d, 500)),
    })
}

#[tool_router]
impl RigelMcp {
    /// List the collections this server exposes.
    #[tool(
        description = "List the API collections available (name, path, request and environment counts)."
    )]
    async fn list_collections(&self, peer: Peer<RoleServer>) -> CallToolResult {
        let started = Instant::now();
        let call = Call::new("list_collections");
        let mut out = vec![];
        for root in self.collections().clone() {
            match self.load(&root).await {
                Ok(c) => out.push(json!({
                    "name": c.meta.name,
                    "path": root.display().to_string(),
                    "requests": c.flatten().len(),
                    "environments": c.environments.iter().map(|e| e.name.clone()).collect::<Vec<_>>(),
                })),
                Err(e) => out.push(json!({"path": root.display().to_string(), "error": e})),
            }
        }
        self.finish(&peer, started, call, Ok(json!({"collections": out})))
            .await
    }

    /// Tree of saved requests.
    #[tool(
        description = "List the saved requests of a collection as a tree (name, method, URL, path). Use `path` with run_request."
    )]
    async fn list_requests(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("list_requests");
        let r = async {
            let root = self.resolve_root(a.collection.as_deref())?;
            let c = self.load(&root).await?;
            call.redactor = build_scopes(&root, &c, None, &BTreeMap::new())?.redactor;
            Ok(tree(&c.root))
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Request details with secrets masked.
    #[tool(
        description = "Describe one request: method, URL, params, headers, body and auth with {{variable}} references (never secret values). Also previews the agent policy decision."
    )]
    async fn describe_request(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<DescribeArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("describe_request");
        call.request = a.path.clone().or(a.name.clone());
        call.env = a.env.clone();
        let r = async {
            let root = self.resolve_root(a.collection.as_deref())?;
            let c = self.load(&root).await?;
            let env_name = env_for(&root, a.env.as_deref());
            let scopes = build_scopes(&root, &c, env_name.as_deref(), &BTreeMap::new())?;
            call.redactor = scopes.redactor;
            let (anc, item) = Self::find_request(&c, a.path.as_deref(), a.name.as_deref())?;
            let auth = Collection::effective_auth(&anc, &item.request);
            let mut v = describe(&item.request, auth, &item.path);
            let policy = self.policy(&root).await?;
            let method = item.request.method.to_uppercase();
            let url = resolve_url(&item.request.url, &scopes.vars);
            let decision = policy.decide_url(env_name.as_deref(), &method, &url);
            v["policy"] = json!({
                "decision": match &decision {
                    Decision::Allow => "allow".to_owned(),
                    Decision::Deny(r) => format!("deny: {r}"),
                    Decision::Confirm(_) => "needs human confirmation".to_owned(),
                },
                "advisory": if policy.sources.is_empty() { default_advisory(env_name.as_deref(), &method) } else { None },
            });
            Ok(v)
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Environment names and variable keys.
    #[tool(
        description = "List environments of a collection with their variable names. Secret variables are marked; values are never shown."
    )]
    async fn list_environments(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("list_environments");
        let r = async {
            let root = self.resolve_root(a.collection.as_deref())?;
            let c = self.load(&root).await?;
            call.redactor = build_scopes(&root, &c, None, &BTreeMap::new())?.redactor;
            let envs: Vec<Value> = c
                .environments
                .iter()
                .map(|e| {
                    json!({
                        "name": e.name,
                        "variables": e.variables.iter().map(|v| {
                            if v.secret { json!({"key": v.key, "secret": true}) }
                            else { json!({"key": v.key, "value": v.value}) }
                        }).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(json!({"environments": envs}))
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Send one saved request.
    #[tool(
        description = "Run one saved request (by `path` or `name`) and return a COMPACT result: status, timing, size, key headers, a shape summary of the body (or the body itself if tiny) and a `response_id`. Use get_response to pull only the fields you need. Auth is applied by Rigel; you never see credentials."
    )]
    async fn run_request(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<RunRequestArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("run_request");
        call.request = a.path.clone().or(a.name.clone());
        call.env = a.env.clone();
        let r = self.do_run_request(&peer, &mut call, &a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Send one request that is not saved.
    #[tool(
        description = "Send ONE request that is not saved (nothing is written to the project): `method`, `url` (may use {{vars}}), `headers`, `body`, `env`. Variables and the collection's auth are applied the way saved requests get them; the answer is the same compact, redacted result as run_request (use get_response for details). An undefined {{variable}} is refused and named. The target must be a host the project used when this session started (a saved request or an environment URL; files written during the session do not count) or one an allowed_hosts policy lists: a guard against sending credentials to a host you just chose. A write does not follow a redirect to another origin. Anything but GET, HEAD and OPTIONS changes data: the user is asked first (or the server was started with --allow-agent-writes)."
    )]
    async fn send_request(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<SendRequestArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("send_request");
        call.request = Some(format!(
            "{} {}",
            a.method.trim().to_ascii_uppercase(),
            redact_url(&a.url)
        ));
        call.env = a.env.clone();
        let r = self.do_send_request(&peer, &mut call, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Delete an item or a folder of items.
    #[tool(
        description = "Delete a request, manual step or test file (*.req.toml, *.manual.toml) or a folder that holds only such files and folder.toml, inside a collection. Refused: paths outside the collection, symbolic links, the collection root, rigel.toml, and folders with any other file. Reports what was removed and the requirements traceability afterwards (requirements the removed tests verified may now be untested). The files are in git, so a person can restore them."
    )]
    async fn delete_item(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<DeleteItemArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("delete_item");
        call.request = Some(a.path.clone());
        let r = self.do_delete_item(&mut call, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Slice a stored response.
    #[tool(
        description = "Fetch part of a stored response by `response_id`: a `jsonpath`, a byte `range` (START-END or START+LEN), `headers`, or a `grep` regex. Only the selected content is returned."
    )]
    async fn get_response(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<GetResponseArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("get_response");
        call.request = Some(a.response_id.clone());
        let entry = self
            .inner
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .get(&a.response_id)
            .cloned();
        let r = match entry {
            None => Err("unknown or expired response_id; run the request again".into()),
            Some(e) => {
                call.redactor = e.redactor.clone();
                let cap = self.cap_for(&e).await;
                let cache = self.inner.cache.clone();
                tokio::task::spawn_blocking(move || slice_response(&cache, &e, &a, cap))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|x| x)
            }
        };
        self.finish(&peer, started, call, r).await
    }

    /// Run a folder or the whole collection.
    #[tool(
        description = "Run a folder (or whole collection) with its test scripts and return only a summary: counts, and details for failures. Bodies are not returned. Every send, including script and redirect sends, is checked against the agent policy."
    )]
    async fn run_collection(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<RunCollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("run_collection");
        call.request = a.folder.clone();
        call.env = a.env.clone();
        let r = self.do_run_collection(&peer, &mut call, &a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Names-only project view for authoring.
    #[tool(
        description = "Overview of the project for writing tests: environments with variable NAMES (never values), connections (name, kind, family: databases, messaging, storage, observability), collections with folders and items (path, name, kind, method/url or connection/source). Read the guide rigel://docs/file-format before writing files."
    )]
    async fn project_overview(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("project_overview");
        let r = async {
            let root = self.resolve_write_root(a.collection.as_deref())?;
            let project = authoring::project_root(&root);
            let served = self.collections().clone();
            let (v, red) = tokio::task::spawn_blocking(move || {
                let red = project_redactor(&project);
                (authoring::overview(&project, &served, redact_url), red)
            })
            .await
            .map_err(|e| e.to_string())?;
            call.redactor = red;
            Ok(v)
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Write a new item file.
    #[tool(
        description = "Create one item file (HTTP request, db query, message publish/wait, kafka) in a collection folder, from TOML text or a JSON object with the same keys (format: rigel://docs/file-format). It is validated first: syntax, unknown keys, SQL {{variables}}, params count, script lang and literal secrets refuse the write; missing connections/variables are returned as problems. Never put secret values in items: use {{name}}. Returns the written path."
    )]
    async fn create_item(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CreateItemArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("create_item");
        let r = self
            .do_write_item(
                &mut call,
                a.collection.as_deref(),
                WriteTarget::New {
                    folder: a.folder.unwrap_or_default(),
                    file: a.file,
                },
                a.toml,
                a.item,
            )
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Replace an existing item file.
    #[tool(
        description = "Replace an existing item file (by its path inside the collection, from project_overview) with new TOML text or a JSON object. Validated like create_item; nothing is written when a problem blocks."
    )]
    async fn update_item(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<UpdateItemArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("update_item");
        call.request = Some(a.path.clone());
        let r = self
            .do_write_item(
                &mut call,
                a.collection.as_deref(),
                WriteTarget::Existing(a.path),
                a.toml,
                a.item,
            )
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Write a connection file.
    #[tool(
        description = "Create a connection file (connections/<family>/<name>.toml) for a database, broker, object store or log/trace backend, so items and pm.db / pm.messages can use it by name. Settings are validated like the desktop form: known kind and required fields, no literal password/token/key and no password inside a URL (name secrets with *_var keys; the user stores the values in the OS keychain or RIGEL_SECRET_<NAME>), one set of values per connection ({{variables}} for what differs per environment). Connections are read-only: `allow_writes` is refused (a person sets it). Returns the path, the secret names the user must set and any validation problems. Then call test_connection."
    )]
    async fn create_connection(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CreateConnectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("create_connection");
        call.request = Some(a.name.clone());
        let r = async {
            let root = self.resolve_write_root(a.collection.as_deref())?;
            let project = authoring::project_root(&root);
            tokio::task::spawn_blocking(move || {
                let red = project_redactor(&project);
                let nc = crate::connections::NewConnection {
                    name: a.name,
                    kind: a.kind,
                    family: a.family,
                    settings: a.settings,
                    environments: a.environments.unwrap_or_default(),
                    replace: a.replace.unwrap_or(false),
                };
                let out = crate::connections::create(&project, &nc).map(|mut v| {
                    if let Some(rel) = v["path"].as_str() {
                        let report = rigel_workspace::validate::validate(&project.join(rel));
                        if let Ok(r) = serde_json::to_value(&report)
                            && r["problems"].as_array().is_some_and(|p| !p.is_empty())
                        {
                            v["problems"] = r["problems"].clone();
                        }
                    }
                    v
                });
                (out, red)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|(out, red)| {
                call.redactor = red;
                out
            })
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Check that a connection can be reached (and, for databases, logged in to).
    #[tool(
        description = "Check a connection works, without running a statement or sending a message: a database connection is opened with the environment's variables and the user's stored secrets (connect, log in, ping); a broker, object store or log backend gets a TCP reachability check of the addresses in its file (no login). Needs a trusted project. Policy (allowed hosts) applies. Returns ok, what was checked, the time taken and the error (secrets masked) when it fails."
    )]
    async fn test_connection(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<TestConnectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("test_connection");
        call.request = Some(a.name.clone());
        let r = self.do_test_connection(&mut call, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Generate a cross-service test folder.
    #[tool(
        description = "Create a cross-service test as a folder of numbered items with Python test scripts: steps of type http (method, url, headers, params [{key, value}] as query parameters, auth as the item [auth] object e.g. {\"type\": \"bearer\", \"token\": \"{{api_token}}\"}, json, expect_status), db (connection, sql with $1/?/@P1 placeholders, params, expect_rows), message (source like kafka:order-events, connection, match {key, body_contains, json_path, equals}, timeout_ms) and redis (connection, key). With `validation` it is written into every step (any failing step fails the requirement). Each step may `expect` [{path, equals | not_equals | equals_var | not_equals_var | contains | exists}] and `save` [{var, path}] values that later steps use as {{var}}. Every step is validated like create_item: literal secrets in headers, params or auth refuse the write. Returns the paths and any problems; the user sees the files in the Rigel app and runs them."
    )]
    async fn create_cross_test(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CrossTestArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("create_cross_test");
        call.request = Some(a.folder.clone());
        let r = self.do_cross_test(&mut call, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// `rigel validate` over MCP.
    #[tool(
        description = "Validate the project (or one file/folder of it): every problem with file, line, code and a fix hint (TOML errors, unknown keys, missing connections, {{var}} in SQL, params count, script lang, variables no environment defines, literal secrets, folder [[fixtures]]). Values are never quoted. `overrides` lists every reviewed not-secret.toml entry (written by a person, never by an agent)."
    )]
    async fn validate(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<ValidateArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("validate");
        call.request = a.path.clone();
        let r = async {
            let root = self.resolve_write_root(a.collection.as_deref())?;
            let project = authoring::project_root(&root);
            let target = match a.path.as_deref().filter(|p| !p.trim().is_empty()) {
                None => project.clone(),
                Some(p) => {
                    let t = project.join(p.trim_start_matches(['/', '\\']));
                    if !rigel_model::portable::is_within(&t, &project) {
                        return Err(format!("`{p}` is not a file or folder of the project"));
                    }
                    t
                }
            };
            let (report, red) = tokio::task::spawn_blocking(move || {
                let mut report = rigel_workspace::validate::validate(&target);
                // Same project-level traceability problems as `rigel validate`.
                rigel_assure::trace::extend_report(&mut report, &target);
                (report, project_redactor(&project))
            })
            .await
            .map_err(|e| e.to_string())?;
            call.redactor = red;
            serde_json::to_value(&report).map_err(|e| e.to_string())
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Run an item or folder with a per-step result.
    #[tool(
        description = "Run an item or folder (path from project_overview) in an environment, with its scripts, database and message steps, and return one compact entry per step: ok, status, what was sent, failing assertions, script output lines and the end-to-end timeline (db queries, message waits). Policy (allowed hosts, production guard) applies; production writes and publishes are refused."
    )]
    async fn run(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<RunArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("run");
        call.request = a.path.clone();
        call.env = a.env.clone();
        let args = RunCollectionArgs {
            collection: a.collection,
            folder: a.path,
            env: a.env,
            iterations: Some(1),
            vars: a.vars,
        };
        let scope = args.folder.clone().unwrap_or_default();
        let r = async {
            let ex = self.execute(&peer, &mut call, &args).await?;
            let mut out = run_view(&ex);
            // What the run checked, in plain English (when `path` names a folder or item).
            if let Ok(root) = self.resolve_root(args.collection.as_deref())
                && let Ok(c) = self.load(&root).await
                && let Ok(s) = rigel_assure::summarize(&c, &scope)
            {
                out["what_this_tests"] = json!(s.lines());
            }
            Ok(out)
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// "What this tests" in plain English.
    #[tool(
        description = "Summarize what a folder, item or collection tests, in plain English and without running it: one line per check (HTTP status/body assertions, database rows and columns, message waits, Redis keys, rigel.test / pm.test names), the values each step saves, steps that check nothing (flagged) and custom code to review. Use it to check tests you wrote."
    )]
    async fn summarize(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<SummarizeArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("summarize");
        call.request = a.path.clone();
        let r = async {
            let (root, scope) = self.scope_of(a.collection.as_deref(), a.path.as_deref())?;
            let project = authoring::project_root(&root);
            let (out, red) = tokio::task::spawn_blocking(move || {
                let red = project_redactor(&project);
                let out = load_collection(&root)
                    .map_err(|e| fs_error_text(&e))
                    .and_then(|c| rigel_assure::summarize(&c, &scope))
                    .map(|s| {
                        json!({
                            "title": s.title,
                            "summary": s.lines(),
                            "checks": s.checks,
                            "to_review": s.custom,
                            "steps_without_check": s.unchecked_steps,
                        })
                    });
                (out, red)
            })
            .await
            .map_err(|e| e.to_string())?;
            call.redactor = red;
            out
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Prove the tests can fail.
    #[tool(
        description = "Check that a folder's tests can fail: run it once (it must pass), then once per deliberate fault (the response its checks see replaced, each expected value changed, a step that saves a value skipped) and report every fault no test noticed as 'this test cannot fail: <why>'. Each fault is a full run of the folder (policy applies; production environments are refused; needs a trusted project). Use it after writing tests."
    )]
    async fn prove(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<ProveArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("prove");
        call.request = a.path.clone();
        call.env = a.env.clone();
        let r = self.do_prove(&peer, &mut call, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Coverage by service.
    #[tool(
        description = "Coverage by service for the project: endpoints (from an OpenAPI file in the project, else from the requests), database tables, message topics and Redis keys, each marked checked (a step with a check uses it), called only (no check), or never touched (spec endpoints no request hits)."
    )]
    async fn coverage(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CoverageArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("coverage");
        let r = async {
            let root = self.resolve_write_root(a.collection.as_deref())?;
            let project = authoring::project_root(&root);
            let (out, red) = tokio::task::spawn_blocking(move || {
                let cov = rigel_assure::coverage(&project, None);
                (
                    serde_json::to_value(&cov).map_err(|e| e.to_string()),
                    project_redactor(&project),
                )
            })
            .await
            .map_err(|e| e.to_string())?;
            call.redactor = red;
            out
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// The agent's recent calls.
    #[tool(
        description = "Show your last N tool calls (all_agents=true also shows other sessions' calls). Each call records the MCP client name and version from the handshake and a per-session id; `label` is a self-reported display name and is not authenticated (tool, request, status, duration, bytes returned, policy decision)."
    )]
    async fn history(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<HistoryArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let call = Call::new("history");
        let n = a.limit.unwrap_or(10).clamp(1, 100);
        let session = (!a.all_agents.unwrap_or(false)).then_some(self.inner.session.as_str());
        let entries = self.inner.audit.tail(n, session).await;
        self.finish(&peer, started, call, Ok(json!({"calls": entries})))
            .await
    }

    /// The project's requirements.
    #[tool(
        description = "List the project's requirements (requirements.toml): id, text, risk, source. Read this before adding requirements or tests, so ids are not duplicated."
    )]
    async fn list_requirements(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("list_requirements");
        let r = self
            .on_project(&mut call, a.collection.as_deref(), |p| {
                validation::list_requirements(p)
            })
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Add a requirement.
    #[tool(
        description = "Add one requirement to requirements.toml: `text` (one testable sentence), `risk` (low|medium|high, required), optional `id` (unique; default the next REQ-###) and `source` (e.g. 'URS v2 4.1'). Text that looks like a credential is refused. Requirements are never deleted by tools: removing one is a human decision made in review."
    )]
    async fn add_requirement(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<AddRequirementArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("add_requirement");
        call.request = a.id.clone();
        let r = self
            .on_project(&mut call, a.collection.as_deref(), move |p| {
                validation::add_requirement(
                    p,
                    a.id.as_deref(),
                    &a.text,
                    &a.risk,
                    a.source.as_deref(),
                )
            })
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Change a requirement.
    #[tool(
        description = "Change the text, risk or source of an existing requirement by id. It cannot delete or rename one: deleting a requirement stays a human action (edit requirements.toml in review)."
    )]
    async fn update_requirement(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<UpdateRequirementArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("update_requirement");
        call.request = Some(a.id.clone());
        let r = self
            .on_project(&mut call, a.collection.as_deref(), move |p| {
                validation::update_requirement(
                    p,
                    &a.id,
                    a.text.as_deref(),
                    a.risk.as_deref(),
                    a.source.as_deref(),
                )
            })
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Create a linked test case.
    #[tool(
        description = "Create a validation test case linked to requirements: an automated item (`toml` or `item`; any kind create_item supports: http, db, message, kafka) or a manual step (`name` + `instructions`, written as *.manual.toml). `validation` is required: verifies (existing requirement ids, at least one), phase (IQ|OQ|PQ), expected (plain English), optional risk. Unknown requirement ids, invalid items and literal secrets are refused and nothing is written. Read the prompt validation_guide first."
    )]
    async fn create_test_case(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CreateTestCaseArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("create_test_case");
        call.request = a.file.clone().or_else(|| a.name.clone());
        let r = self.do_create_test_case(&mut call, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Requirement to test matrix.
    #[tool(
        description = "Traceability of the project: one row per requirement (risk, the tests that verify it, status), and problems: untested requirements, tests that cite unknown ids, high-risk requirements checked only by manual steps. `clean: true` means no problems. Compact and capped."
    )]
    async fn traceability(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("traceability");
        let r = self
            .on_project(&mut call, a.collection.as_deref(), |p| {
                validation::trace_view(p)
            })
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Run the protocol and write evidence.
    #[tool(
        description = "Run the validation protocol in an environment and write an evidence folder (evidence.json, report.html, captures, SHA256SUMS). Needs a trusted project and the user's approval in the chat each time (it sends real requests and creates evidence); a client that cannot ask is refused and the user runs `rigel protocol run` themselves. Requires `env` and `tester`; the MCP client and session are recorded in the evidence as executed_via. Production stays read-only. Returns verdict (pass|fail|incomplete), counts, capped deviations, pending manual steps, the evidence path and fingerprint, not the evidence itself. An uncommitted project gives a DRY RUN that is not evidence."
    )]
    async fn run_protocol(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<RunProtocolArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("run_protocol");
        call.request = a.folder.clone();
        call.env = Some(a.env.clone());
        let r = self.do_run_protocol(&peer, &mut call, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Verify an evidence folder.
    #[tool(
        description = "Check an evidence folder against its SHA256SUMS: integrity OK or MISMATCH, the files that differ, are missing or were added, and the fingerprint (sha256 of SHA256SUMS) to compare with the one recorded outside the folder. Integrity is not the run's result: also read verdict (pass|fail|incomplete) and dry_run (a dry run is not evidence) before calling the evidence good."
    )]
    async fn verify_evidence(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<VerifyEvidenceArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("verify_evidence");
        call.request = Some(a.evidence.clone());
        let r = self
            .on_project(&mut call, a.collection.as_deref(), move |p| {
                let given = std::path::PathBuf::from(&a.evidence);
                let dir = if given.is_absolute() {
                    given
                } else {
                    p.join(given)
                };
                let dir = std::fs::canonicalize(&dir)
                    .map_err(|_| format!("no evidence folder at `{}`", a.evidence))?;
                let base = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
                if !dir.starts_with(&base) {
                    return Err("the evidence folder must be inside the project".into());
                }
                let report = rigel_assure::protocol::verify(&dir)?;
                Ok(validation::verify_view(&report, &a.evidence))
            })
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Render a PDF report of an evidence folder (ADR 0045).
    #[tool(
        description = "Render a PDF report of an evidence folder with the built-in template or a project template (reports/<name>.typ, Typst; read validation_guide for the template inputs) and add it to the folder: report.pdf or report-<template>.pdf. It goes through the folder's change history like a manual-step signature (refused when the folder fails verification) and never changes a result. Typst errors come back with file:line:column. Returns the file name, its sha256 and the folder's new fingerprint."
    )]
    async fn render_report(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<RenderReportArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("render_report");
        call.request = Some(a.evidence.clone());
        let r = self
            .on_project(&mut call, a.collection.as_deref(), move |p| {
                crate::report::render_report(p, &a.evidence, a.template.as_deref(), a.pdfa)
            })
            .await;
        self.finish(&peer, started, call, r).await
    }

    /// Create the project (project-less start).
    #[tool(
        description = "Create a Rigel project (rigel-project.toml, a `local` environment, .gitignore, AGENTS.md) and a first empty collection in the folder this server was started in, or in a folder inside it (`dir`). Only available while there is no project; refuses when one exists and never writes outside the starting folder. Started in the home folder: give `dir` (a relative folder below it, no `..`, not hidden); the user is asked to confirm in the chat first, and a project at the home folder itself or a filesystem root is always refused. The session switches to the new project at once: no restart. The new project is not trusted to run scripts (run_protocol needs the user to start the server with --trust-project)."
    )]
    async fn create_project(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CreateProjectArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("create_project");
        call.request = a.dir.clone();
        let r = self.do_create_project(&peer, a).await;
        self.finish(&peer, started, call, r).await
    }

    /// Set the position of a folder.
    #[tool(
        description = "Set the run order of a folder (`seq` in folder.toml): folders and items load and run in ascending `order`, ties by name. Use it so IQ runs before OQ before PQ (1, 2, 3). Creates the folder when missing; other folder settings are kept."
    )]
    async fn set_folder_order(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<SetFolderOrderArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("set_folder_order");
        call.request = Some(a.folder.clone());
        let r = async {
            let root = self.resolve_write_root(a.collection.as_deref())?;
            let project = authoring::project_root(&root);
            let (folder, order) = (a.folder.clone(), a.order);
            tokio::task::spawn_blocking(move || {
                let path = rigel_assure::author::set_folder_seq(&root, &folder, order)?;
                Ok(json!({
                    "folder": folder,
                    "order": order,
                    "file": rigel_assure::author::rel(&project, &path),
                }))
            })
            .await
            .map_err(|e| e.to_string())?
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Write a plain variable into an environment file.
    #[tool(
        description = "Write a plain (non-secret) variable into environments/<env>.toml, creating the environment when missing: `env`, `key`, `value`, optional `description`. Refuses secret-looking keys or values (passwords, tokens, keys, connection strings with credentials), secret variables and production environments; secrets go in the vault/keychain via the Rigel app or `rigel secrets`, or RIGEL_SECRET_* in CI, never in a file. Read the names back with project_overview (variables and secret_variables, no values)."
    )]
    async fn set_env_var(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<SetEnvVarArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("set_env_var");
        call.request = Some(format!("{}/{}", a.env, a.key));
        call.env = Some(a.env.clone());
        let r = async {
            let root = self.resolve_write_root(a.collection.as_deref())?;
            let project = authoring::project_root(&root);
            let (red, out) = tokio::task::spawn_blocking(move || {
                let out = authoring::set_env_var(
                    &project,
                    &a.env,
                    &a.key,
                    &a.value,
                    a.description.as_deref(),
                );
                (project_redactor(&project), out)
            })
            .await
            .map_err(|e| e.to_string())?;
            call.redactor = red;
            out
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Start the folder fixtures for the session.
    #[tool(
        description = "Start the `[[fixtures]]` of a folder (and of the folders above and below it), or of the whole collection: Rigel's own test services only, `rigel mock` serving saved examples or an OpenAPI file and `rigel services` (mail, sms, webhooks, oidc), on loopback. Trusted projects only. They stay up for the session: runs of those folders reset them instead of starting their own. Runs start and stop fixtures by themselves, so call this only to explore against them (run_request). Returns what runs and the run values (rigel_mock_base, ...)."
    )]
    async fn start_fixtures(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<FixturesArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("start_fixtures");
        call.request = a.folder.clone();
        let r = async {
            let root = self.resolve_root(a.collection.as_deref())?;
            let trust = self.inner.cfg.trust_for(&root);
            let out = self
                .inner
                .fixtures
                .start(&root, a.folder.as_deref(), trust)
                .await;
            if out.is_err() && trust != Trust::Full {
                call.decision = "deny: project not trusted".into();
            }
            out
        }
        .await;
        self.finish(&peer, started, call, r).await
    }

    /// Reset the session's fixtures.
    #[tool(
        description = "Put the fixtures started with start_fixtures back to a fresh state without restarting them: a mock forgets its calls and its `@N` fault counters (a throttle answers 429 again), services drop what they captured."
    )]
    async fn reset_fixtures(&self, peer: Peer<RoleServer>) -> CallToolResult {
        let started = Instant::now();
        let call = Call::new("reset_fixtures");
        let r = self.inner.fixtures.reset().await;
        self.finish(&peer, started, call, r).await
    }

    /// Stop the session's fixtures.
    #[tool(
        description = "Stop the fixtures started with start_fixtures (they also stop when the session ends)."
    )]
    async fn stop_fixtures(&self, peer: Peer<RoleServer>) -> CallToolResult {
        let started = Instant::now();
        let call = Call::new("stop_fixtures");
        let r = self.inner.fixtures.stop().await;
        self.finish(&peer, started, call, r).await
    }

    /// The validation guide as a tool.
    #[tool(
        description = "Read-only: the validation guide (also the prompt validation_guide and the resource rigel://docs/validation, for agents that cannot call prompts). With `platform` (databricks, aws, snowflake, postgres, mysql) it includes the order of work, safety rules and a request example per phase; without, the general guide. Call this first when building a validation protocol."
    )]
    async fn validation_guide(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<ValidationGuideArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let call = Call::new("validation_guide");
        let r = match a
            .platform
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            Some(p) => guide::validation_guide(p, a.system.as_deref())
                .map(|text| json!({"platform": p.to_ascii_lowercase(), "guide": text})),
            None => Ok(json!({
                "platforms": guide::PLATFORMS,
                "guide": guide::VALIDATION_DOC,
                "next": "Call validation_guide again with a `platform` for the order of work and examples.",
            })),
        };
        self.finish(&peer, started, call, r).await
    }
}

impl RigelMcp {
    async fn do_create_project(
        &self,
        peer: &Peer<RoleServer>,
        a: CreateProjectArgs,
    ) -> Result<Value, String> {
        if let Some(p) = &self.inner.cfg.project_root {
            return Err(format!(
                "a Rigel project already exists at {} (it has no collection yet); {}",
                p.display(),
                self.no_collection_msg()
            ));
        }
        if !self.no_project() {
            return Err("a Rigel project is already open in this session; create_project only works before one exists".into());
        }
        let base = self.inner.cfg.create_root.clone().ok_or(
            "there is no folder here where a project may be created (the server was started in a filesystem root or without a folder): start your agent inside the repository folder",
        )?;
        let in_home = self.inner.cfg.create_in_home;
        if in_home {
            let dir = home_dir_arg(a.dir.as_deref())?;
            let (name, _, _) = client_identity(peer);
            let prompt = format!(
                "Create a Rigel project in {}? The MCP server was started in your home folder, \
                 so the agent asks first. Rigel writes rigel-project.toml, a `local` \
                 environment, .gitignore, AGENTS.md and an empty collection there, nothing \
                 else. Requested by the MCP client {name}.",
                base.join(&dir).display()
            );
            match peer.elicit::<Approval>(prompt).await {
                Ok(Some(ap)) if ap.approve => {}
                Ok(_) | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
                    return Err(
                        "the user declined creating a project there; nothing was written".into(),
                    );
                }
                Err(_) => {
                    return Err(
                        "the server was started in your home folder, where creating a project \
                         needs the user's confirmation in the chat, and this client cannot ask \
                         (no elicitation support); nothing was written. Ask the user to start \
                         the agent inside the project's folder instead"
                            .into(),
                    );
                }
            }
        }
        let url = a
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(|u| {
                let parsed = url::Url::parse(u)
                    .ok()
                    .filter(|p| matches!(p.scheme(), "http" | "https") && p.has_host())
                    .ok_or_else(|| {
                        "`base_url` must be an http:// or https:// address".to_owned()
                    })?;
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err("`base_url` must not contain credentials".to_owned());
                }
                Ok(u.to_owned())
            })
            .transpose()?;
        let dir = a.dir.clone().unwrap_or_default();
        let name = a.name.clone();
        let coll = a
            .collection
            .clone()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| "tests".into());
        let (project, collection) = tokio::task::spawn_blocking(move || {
            let home =
                directories::BaseDirs::new().and_then(|b| std::fs::canonicalize(b.home_dir()).ok());
            create_project_in(
                &base,
                &dir,
                name.as_deref(),
                url.as_deref(),
                &coll,
                in_home,
                home.as_deref(),
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        // Switch the session to the new project.
        *self
            .inner
            .collections
            .write()
            .unwrap_or_else(|e| e.into_inner()) = vec![collection.clone()];
        let _ = peer.notify_tool_list_changed().await;
        let trusted = self.inner.cfg.trust_for(&project) == Trust::Full;
        Ok(json!({
            "created": project.display().to_string(),
            "collection": collection.display().to_string(),
            "environment": "local",
            "switched": true,
            "trusted": trusted,
            "note": format!(
                "The session now serves this project and the other tools work now (if your client does not show them, restart the MCP server). Next: validation_guide, then add_requirement and create_test_case. {}",
                if trusted {
                    "The project is trusted because the server was started with --trust for a folder that contains it."
                } else {
                    "Scripts and run_protocol stay disabled for it until the user restarts the server with --trust-project."
                }
            ),
        }))
    }
}

/// Create a project (and its first collection) at `dir` inside `base`. Never outside `base`,
/// never over an existing project.
fn create_project_in(
    base: &Path,
    dir: &str,
    name: Option<&str>,
    base_url: Option<&str>,
    collection: &str,
    in_home: bool,
    home: Option<&Path>,
) -> Result<(PathBuf, PathBuf), String> {
    use std::path::Component;
    if in_home {
        home_dir_arg(Some(dir))?;
    }
    let rel = Path::new(dir.trim());
    if rel
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
    {
        return Err("`dir` must be the starting folder or a folder inside it (no `..`)".into());
    }
    let base =
        std::fs::canonicalize(base).map_err(|e| format!("cannot open {}: {e}", base.display()))?;
    let target = if rel.is_absolute() {
        rel.to_path_buf()
    } else {
        base.join(rel)
    };
    // Resolve the deepest existing part, so a symlink cannot lead out of the base.
    let mut existing = target.as_path();
    while !existing.exists() {
        existing = existing.parent().ok_or("`dir` is not a usable folder")?;
    }
    let real = std::fs::canonicalize(existing).map_err(|e| e.to_string())?;
    let unfit = |p: &Path| p.parent().is_none() || home == Some(p);
    // Started in the home folder (confirmed by the user): a new folder below it. `dir` is a
    // plain relative path (checked above), so the target is never the home folder itself;
    // an existing target that resolves to home or a root is refused just below.
    let base_ok = in_home && base.parent().is_some() && target != base;
    if (unfit(&base) && !base_ok) || (existing == target && unfit(&real)) {
        return Err(
            "refusing to create a project in your home folder or a filesystem root: start your agent inside the repository folder"
                .into(),
        );
    }
    if !real.starts_with(&base) {
        return Err(format!(
            "`dir` must be {} or a folder inside it",
            base.display()
        ));
    }
    if let Some(found) = rigel_model::project::find_project(&target) {
        return Err(format!(
            "a Rigel project already exists at {}; nothing was created",
            found.display()
        ));
    }
    // Inside a collection (rigel.toml here or in a folder up to the start folder)?
    let mut up = Some(target.as_path());
    while let Some(d) = up {
        if d.join(rigel_model::fs::COLLECTION_FILE).is_file() {
            return Err(format!(
                "{} is a Rigel collection; create the project in a folder outside it. Nothing was created",
                d.display()
            ));
        }
        if d == base {
            break;
        }
        up = d.parent();
    }
    let name = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .or_else(|| target.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "My project".into());
    clean_name(&name)?;
    clean_name(collection)?;
    // Check the first collection's folder before writing anything, so there is no half state.
    let coll_dir = target
        .join(rigel_model::project::COLLECTIONS_DIR)
        .join(rigel_workspace::scaffold::collection_dir_name(collection));
    if std::fs::read_dir(&coll_dir).is_ok_and(|mut d| d.next().is_some()) {
        return Err(format!(
            "{} already has files; pick another `collection` name. Nothing was created",
            coll_dir.display()
        ));
    }
    rigel_model::project::create_project_with(&target, &name, base_url)
        .map_err(|e| e.to_string())?;
    let coll = rigel_workspace::scaffold::create_collection(
        &target,
        collection,
        rigel_workspace::scaffold::Template::Empty,
    )
    .map_err(|e| {
        format!(
            "the project files were written at {} but the first collection could not be created ({e}); the session was not switched. Ask the user to run `rigel new collections/{}` there",
            target.display(),
            rigel_workspace::scaffold::collection_dir_name(collection)
        )
    })?;
    Ok((target, coll))
}

/// `dir` for a project below the home folder: required, relative, no `..`, no hidden or empty
/// parts (so never `~/.ssh/x`, never the home folder itself).
fn home_dir_arg(dir: Option<&str>) -> Result<String, String> {
    use std::path::Component;
    let d = dir.map(str::trim).unwrap_or_default();
    let rel = Path::new(d);
    let parts: Vec<Component> = rel.components().collect();
    let plain = !parts.is_empty()
        && parts.iter().all(|c| match c {
            Component::Normal(s) => !s.to_string_lossy().starts_with('.'),
            _ => false,
        });
    if d.is_empty() || rel.is_absolute() || !plain || d.len() > 200 {
        return Err(
            "the server was started in your home folder: give `dir`, a new folder below it \
             such as `work/orders-validation` (relative, no `..`, no hidden folders). A \
             project at the home folder itself is never created"
                .into(),
        );
    }
    Ok(d.to_owned())
}

fn clean_name(n: &str) -> Result<(), String> {
    if n.len() > 100 || n.chars().any(char::is_control) {
        return Err("names must be short plain text".into());
    }
    Ok(())
}

impl RigelMcp {
    /// Smallest `max_response_bytes` across the served collections' policies.
    async fn policy_cap(&self) -> Option<usize> {
        let mut cap: Option<usize> = None;
        for root in &self.collections() {
            if let Ok(p) = self.policy(root).await
                && let Some(m) = p.max_response_bytes
            {
                cap = Some(cap.map_or(m, |c| c.min(m)));
            }
        }
        cap
    }

    async fn cap_for(&self, e: &Entry) -> usize {
        let _ = e;
        self.policy_cap()
            .await
            .map_or(DEFAULT_MAX_RESPONSE_BYTES, |m| {
                m.min(DEFAULT_MAX_RESPONSE_BYTES)
            })
    }

    /// Refuse agent overrides that move the request to another origin unless
    /// an `allowed_hosts` policy vouches for the new one.
    fn check_origin_change(
        policy: &EffectivePolicy,
        saved_url: &str,
        new_url: &str,
        has_overrides: bool,
    ) -> Result<(), String> {
        if !has_overrides {
            return Ok(());
        }
        let (Some(old), Some(new)) = (Origin::of_url(saved_url), Origin::of_url(new_url)) else {
            return Ok(());
        };
        if old.same_origin(&new) {
            return Ok(());
        }
        if old.scheme.as_deref() == Some("https") && new.scheme.as_deref() == Some("http") {
            return Err(format!(
                "vars would downgrade the request from https to http ({}); refused",
                new.host
            ));
        }
        if !policy.restricts_hosts() {
            return Err(format!(
                "vars would send this request to {}:{} instead of {}:{}; refused because no \
                 allowed_hosts policy lists the new host (credentials would travel with it)",
                new.host,
                new.port.unwrap_or(0),
                old.host,
                old.port.unwrap_or(0)
            ));
        }
        Ok(())
    }

    /// A one-off request may only go where the project already went when this session
    /// started (a saved request or an environment URL) or where an `allowed_hosts` policy says:
    /// variables and the collection's auth travel with it, so an agent must not aim them at a
    /// new host. Files the session itself wrote do not count. This keeps credentials from a
    /// host the agent just invented; it is not a boundary against a person's own edits.
    fn origin_known(
        baseline: &[Origin],
        policy: &EffectivePolicy,
        url: &str,
    ) -> Result<(), String> {
        let Some(target) = Origin::of_url(url) else {
            return Err(format!(
                "`url` is not a valid absolute URL: {}",
                redact_url(url)
            ));
        };
        if policy.restricts_hosts() && policy.origin_allowed(&target) {
            return Ok(());
        }
        if baseline.iter().any(|o| o.same_origin(&target)) {
            return Ok(());
        }
        Err(format!(
            "{}:{} is not a host this project used when the session started (no saved request \
             or environment URL pointed there; files written during the session do not count). \
             Ask the user to list it in an `allowed_hosts` agent policy; this stops credentials \
             from being sent to a host the agent just chose",
            target.host,
            target.port.unwrap_or(0)
        ))
    }

    /// Like [`Self::origin_known`] for a connection or non-HTTP item address: the host and
    /// port must match a session-start connection endpoint (the scheme is not compared:
    /// `tcp://db:5432/` and `postgres://db:5432` are the same place).
    fn endpoint_known(
        baseline: &[Origin],
        policy: &EffectivePolicy,
        target: &str,
    ) -> Result<(), String> {
        let Some(t) = Origin::of_url(&endpoint_url(target)) else {
            return Err(format!(
                "`{}` is not an address this server can check",
                redact_url(target)
            ));
        };
        if policy.restricts_hosts() && policy.origin_allowed(&t) {
            return Ok(());
        }
        if baseline
            .iter()
            .any(|o| o.host.eq_ignore_ascii_case(&t.host) && o.port == t.port)
        {
            return Ok(());
        }
        Err(format!(
            "{}:{} is not a host this project used when the session started (no saved \
             connection, item or environment value pointed there; files written during the \
             session do not count). Ask the user to list it in an `allowed_hosts` agent \
             policy; this stops saved credentials from going to a host the agent just chose",
            t.host,
            t.port.unwrap_or(0)
        ))
    }

    /// Send, following redirects by hand so every hop passes the policy and
    /// credentials never cross an origin boundary.
    #[allow(clippy::too_many_arguments)]
    async fn send_following(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        policy: &EffectivePolicy,
        env: Option<&str>,
        first: PreparedRequest,
        settings: &RequestSettings,
        wire: &mut Vec<PreparedRequest>,
        rules: &HopRules<'_>,
    ) -> Result<(HttpResponse, PreparedRequest), String> {
        let follow = settings.follow_redirects;
        let mut st = settings.clone();
        st.follow_redirects = false;
        let mut cur = first;
        let mut hops = 0;
        loop {
            let inner = self.inner.clone();
            let (req, st2) = (cur.clone(), st.clone());
            // The governance policy's address rules judge the address really dialed.
            let filter = rules.governance.and_then(|g| g.address_filter(&cur.method));
            let resp = off_thread(move || async move {
                let hook = |_: &str, _: &str, _: &[rigel_script::Header]| Ok(());
                inner
                    .http
                    .send_filtered(&req, &st2, &hook, filter)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await??;
            if !follow || !matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                return Ok((resp, cur));
            }
            let Some(loc) = resp.header("location") else {
                return Ok((resp, cur));
            };
            hops += 1;
            if hops > MAX_REDIRECTS {
                return Err(format!("more than {MAX_REDIRECTS} redirects"));
            }
            let next_url = url::Url::parse(&cur.url)
                .and_then(|b| b.join(loc))
                .map_err(|e| format!("bad redirect location: {e}"))?;
            if !matches!(next_url.scheme(), "http" | "https") {
                return Err(format!(
                    "redirect to unsupported scheme {:?}",
                    next_url.scheme()
                ));
            }
            let to_get = (resp.status == 303 && !cur.method.eq_ignore_ascii_case("HEAD"))
                || (matches!(resp.status, 301 | 302) && cur.method.eq_ignore_ascii_case("POST"));
            let method = if to_get {
                "GET".to_owned()
            } else {
                cur.method.clone()
            };
            let d = policy.decide_url(env, &method, next_url.as_str());
            self.enforce(peer, call, d).await?;
            if let Some(g) = rules.governance {
                // A hop that keeps the method sends the body again: judged with it.
                let body = match &cur.body {
                    PreparedBody::Bytes(b) if !to_get => Some(&b[..]),
                    _ => None,
                };
                g.check_request(&method, next_url.as_str(), &cur.headers, body)
                    .map_err(|e| {
                        call.decision = format!("deny: {e}");
                        format!("refused by policy: {e}")
                    })?;
            }
            let crossing = match (Origin::of_url(&cur.url), Origin::of_url(next_url.as_str())) {
                (Some(a), Some(b)) => !a.same_origin(&b),
                _ => true,
            };
            // A data-changing request must not follow a redirect to another origin (the body
            // and the approval were for the first one).
            if crossing && writes::http_is_write(&method) {
                let why = format!(
                    "redirect to another origin would repeat {method}; refused (nothing was sent \
                     there)"
                );
                call.decision = format!("deny: {why}");
                return Err(why);
            }
            if let Some(b) = rules.baseline {
                Self::origin_known(b, policy, next_url.as_str()).inspect_err(|e| {
                    call.decision = format!("deny: {e}");
                })?;
            }
            let mut next = cur.clone();
            next.url = next_url.to_string();
            next.method = method;
            if to_get {
                next.body = PreparedBody::None;
                next.headers
                    .retain(|h| !h.key.to_ascii_lowercase().starts_with("content-"));
            }
            if crossing {
                next.headers.retain(|h| {
                    !is_sensitive_header(&h.key) && !h.key.eq_ignore_ascii_case("host")
                });
            }
            wire.push(next.clone());
            cur = next;
        }
    }

    async fn do_run_request(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: &RunRequestArgs,
    ) -> Result<Value, String> {
        let root = self.resolve_root(a.collection.as_deref())?;
        let c = self.load(&root).await?;
        let (anc, item) = Self::find_request(&c, a.path.as_deref(), a.name.as_deref())?;
        call.request = Some(item.path.clone());
        self.send_one(
            peer,
            call,
            SendOne {
                root: &root,
                anc: &anc,
                req: &item.request,
                env: a.env.as_deref(),
                agent_vars: a.vars.clone().unwrap_or_default(),
                timeout: a.timeout,
                one_off: false,
            },
            &c,
        )
        .await
    }

    /// Send one request (saved or one-off) with variables, auth, policy, the agent-write
    /// approval and masking; returns the compact result.
    async fn send_one(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        s: SendOne<'_>,
        c: &Collection,
    ) -> Result<Value, String> {
        let SendOne {
            root,
            anc,
            req,
            env: env_arg,
            agent_vars,
            timeout,
            one_off,
        } = s;
        check_agent_vars(&agent_vars)?;
        // The environment the request really uses (the project's selected one when none is
        // named): policy, the prompt and the advisory all see this one.
        // Hosts the project used when the session started (see `check_origin` below).
        let session_baseline = self.inner.baseline.get(root);
        let baseline: Vec<Origin> = session_baseline.map(|h| h.http.clone()).unwrap_or_default();
        let env_owned = env_for(root, env_arg);
        let env_arg = env_owned.as_deref();
        call.env = env_owned.clone();
        let mut scopes = build_scopes(root, c, env_arg, &agent_vars)?;
        let _resolver = resolve_refs(&mut scopes, self.inner.cfg.trust_for(root)).await?;
        call.redactor = scopes.redactor.clone();
        let eff_auth = Collection::effective_auth(anc, req);
        check_auth_overrides(&[eff_auth], &scopes.saved_vars, &agent_vars)?;

        // The engine's request-building futures are not `Send`, so they run on
        // a blocking-pool thread with their own `block_on`.
        let (prepared, display_url) = {
            let (req, auth, vars, root) = (
                req.clone(),
                eff_auth.clone(),
                scopes.vars.clone(),
                root.to_owned(),
            );
            off_thread(move || async move {
                let view = script_view(&req);
                prepare(&req, &view, &auth, &vars, &root, false)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await??
        };

        // Guardrails run on the fully resolved request, before any network use.
        let policy = self.policy(root).await?;
        // A one-off send is always held to the session-start hosts. A saved request is too
        // when its project existed at session start and no `allowed_hosts` policy decides
        // hosts instead, so an agent cannot rewrite `base_url` (set_env_var, create_item, ...)
        // and then send the saved credentials there (RIGEL-AUDIT-003). Projects created
        // during the session have no baseline: everything in them was written by the agent.
        let check_origin = one_off || (session_baseline.is_some() && !policy.restricts_hosts());
        let saved_url = resolve_url(&script_view(req).url, &scopes.saved_vars);
        Self::check_origin_change(
            &policy,
            &saved_url,
            &prepared.url,
            !one_off && !agent_vars.is_empty(),
        )
        .map_err(|e| {
            call.decision = format!("deny: {e}");
            format!("blocked by agent policy: {e}")
        })?;
        if one_off {
            unresolved_variables(&prepared, env_arg)?;
        }
        if check_origin {
            Self::origin_known(&baseline, &policy, &prepared.url).inspect_err(|e| {
                call.decision = format!("deny: {e}");
            })?;
        }
        // The project's governance policy, as `rigel run` applies it (RIGEL-AUDIT-101): the
        // request's facts (resolved URL, timeout, proxy, TLS, auth) up front, before the
        // agent policy may ask anything, then every hop and token fetch through its guard.
        let trusted = self.inner.cfg.trust_for(root) != Trust::Restricted;
        // ADR 0047: what the resolved content says about the request only reading.
        let content = {
            let body = match &prepared.body {
                PreparedBody::Bytes(b) => Some(&b[..]),
                _ => None,
            };
            let h: Vec<(&str, &str)> = prepared
                .headers
                .iter()
                .map(|h| (h.key.as_str(), h.value.as_str()))
                .collect();
            rigel_policy::classify_http(&prepared.method, &prepared.url, &h, body)
        };
        let read_as = writes::http_is_write(&prepared.method)
            .then(|| content.read_reason().map(str::to_owned))
            .flatten();
        let governance = self.governance(root).await?;
        if let Some(p) = &governance {
            let proxy = |n: Option<&rigel_model::NetworkSettings>| {
                n.is_some_and(|n| n.proxy.mode == rigel_model::ProxyMode::Custom)
            };
            let facts = rigel_policy::RequestFacts {
                name: req.name.clone(),
                method: prepared.method.clone(),
                url: prepared.url.clone(),
                timeout_ms: timeout
                    .map(|t| t.clamp(1, MAX_AGENT_TIMEOUT_MS))
                    .or(req.settings.timeout_ms),
                verify_tls: !trusted || req.settings.verify_tls,
                request_proxy: trusted
                    && (proxy(c.meta.network.as_ref()) || proxy(req.settings.network.as_ref())),
                has_auth: !matches!(
                    eff_auth,
                    rigel_model::Auth::None | rigel_model::Auth::Inherit
                ),
                content,
            };
            crate::protocol::refuse_findings(p, env_arg, &c.meta.name, vec![facts]).map_err(
                |e| {
                    call.decision = format!("deny: {e}");
                    e
                },
            )?;
        }
        let gov = governance.map(|p| {
            Arc::new(rigel_policy::PolicyGuard::new(
                p,
                env_owned.clone(),
                Some(c.meta.name.clone()),
            ))
        });
        let gov_dyn: Option<Arc<dyn SendGuard>> = gov.clone().map(|g| g as Arc<dyn SendGuard>);
        if let Some(g) = &gov {
            // OAuth token URLs too, before the agent policy may ask (RIGEL-AUDIT-071, -101).
            for u in auth_urls(&auth::resolve(eff_auth, &scopes.vars)) {
                g.check_token(&u).map_err(|e| {
                    call.decision = format!("deny: {e}");
                    format!("refused by policy: {e}")
                })?;
            }
        }
        let decision = policy.decide_url(env_arg, &prepared.method, &prepared.url);
        self.enforce(peer, call, decision).await?;
        let headers: Vec<(String, String)> = prepared
            .headers
            .iter()
            .map(|h| (h.key.clone(), h.value.clone()))
            .collect();
        let flags = ScriptWrites::default();
        let mut write_actions =
            writes::writes_of(req, &prepared.method, &headers, &prepared.url, flags);
        if read_as.is_some() {
            // The resolved request is a read (ADR 0047): no write approval for it.
            write_actions.retain(|w| !matches!(w.key, writes::WriteKey::Http(..)));
        }
        let resolved = auth::resolve(eff_auth, &scopes.vars);
        for u in auth_urls(&resolved) {
            // The token endpoint receives the client secret: same hosts rule (RIGEL-AUDIT-003).
            if check_origin {
                Self::origin_known(&baseline, &policy, &u).inspect_err(|e| {
                    call.decision = format!("deny: {e}");
                })?;
            }
            let d = policy.decide_url(env_arg, "POST", &u);
            self.enforce(peer, call, d).await?;
        }
        self.take_rate(&policy, 1)
            .inspect_err(|e| call.decision = format!("deny: {e}"))?;

        call.redactor
            .extend(auth_secrets(&resolved).iter().map(String::as_str));
        let mut settings = req.settings.clone();
        if self.inner.cfg.trust_for(root) == Trust::Restricted {
            // Untrusted collection: its own proxy/TLS overrides do not apply.
            settings.network = None;
            settings.verify_tls = true;
            if let Some(what) = rigel_engine::restricted_file_use(&req.body) {
                return Err(format!("{what} refused: collection root is not trusted"));
            }
        }
        if let Some(t) = timeout {
            settings.timeout_ms = Some(t.clamp(1, MAX_AGENT_TIMEOUT_MS));
        }
        // Ask last: after the rate limit and the trust checks have passed.
        if !write_actions.is_empty() {
            let what = if one_off {
                "This one-off request"
            } else {
                "This request"
            };
            let production = scopes
                .env
                .as_ref()
                .is_some_and(rigel_model::env::is_production_env);
            self.approve_writes(peer, call, &write_actions, env_arg, production, what)
                .await?;
        }
        let token_scope = auth::token_scope(root);
        let first_origin = Origin::of_url(&prepared.url);
        let prepared = {
            let (resolved, inner, scope, gov_dyn) = (
                resolved.clone(),
                self.inner.clone(),
                token_scope.clone(),
                gov_dyn.clone(),
            );
            let mut p = prepared;
            off_thread(move || async move {
                let ctx = AuthContext {
                    http: &inner.http,
                    tokens: &inner.tokens,
                    interactive: false,
                    scope: &scope,
                    // Auth URLs are held to the session hosts before the send; the
                    // governance policy judges the token fetch itself (RIGEL-AUDIT-101).
                    guard: gov_dyn.as_ref(),
                };
                auth::apply(&resolved, &mut p, &ctx)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(p)
            })
            .await??
        };
        let mut wire = vec![prepared.clone()];
        let hops = HopRules {
            baseline: check_origin.then_some(baseline.as_slice()),
            governance: gov.as_deref(),
        };
        let env = env_arg;
        let (mut resp, last) = self
            .send_following(
                peer, call, &policy, env, prepared, &settings, &mut wire, &hops,
            )
            .await?;
        let same_origin = matches!((&first_origin, Origin::of_url(&last.url)),
            (Some(a), Some(b)) if a.same_origin(&b));
        if resp.status == 401 && same_origin {
            let retry = {
                let scope = token_scope.clone();
                let (resolved, inner, last, resp2, gov_dyn) = (
                    resolved.clone(),
                    self.inner.clone(),
                    last.clone(),
                    resp.clone(),
                    gov_dyn.clone(),
                );
                off_thread(move || async move {
                    let ctx = AuthContext {
                        http: &inner.http,
                        tokens: &inner.tokens,
                        interactive: false,
                        scope: &scope,
                        guard: gov_dyn.as_ref(),
                    };
                    auth::challenge(&resolved, &last, &resp2, &ctx).await
                })
                .await?
            };
            if let Ok(Some(retry)) = retry {
                wire.push(retry.clone());
                resp = self
                    .send_following(peer, call, &policy, env, retry, &settings, &mut wire, &hops)
                    .await?
                    .0;
            }
        }
        // Anything credential-like that auth put on the wire is secret.
        for w in &wire {
            collect_wire_secrets(w, &display_url, &mut call.redactor);
        }
        let method = wire.first().map(|w| w.method.clone()).unwrap_or_default();
        call.status = Some(resp.status);

        let policy_cap = policy.max_response_bytes;
        let out = self
            .compact(&resp, &display_url, &call.redactor, policy_cap, req)
            .await?;
        let mut out = out;
        if let Some(adv) = policy
            .sources
            .is_empty()
            .then(|| default_advisory(env_arg, &method))
            .flatten()
        {
            out["advisory"] = json!(adv);
        }
        if let Some(r) = read_as {
            // Why this POST ran as a read, without a write approval (ADR 0047).
            out["read_as"] = json!(r);
        }
        Ok(out)
    }

    async fn do_send_request(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: SendRequestArgs,
    ) -> Result<Value, String> {
        let method = a.method.trim().to_ascii_uppercase();
        if method.is_empty() || method.len() > 16 || !method.chars().all(|c| c.is_ascii_uppercase())
        {
            return Err("`method` must be an HTTP method such as GET or POST".into());
        }
        let url = a.url.trim().to_owned();
        if url.is_empty() {
            return Err("`url` is required".into());
        }
        let root = self.resolve_root(a.collection.as_deref())?;
        let c = self.load(&root).await?;
        let mut req = Request::new("one-off request", &method, &url);
        let mut has_content_type = false;
        for (k, v) in a.headers.iter().flatten() {
            if k.trim().is_empty() || k.chars().any(|c| c.is_control() || c == ':') {
                return Err(format!("invalid header name {k:?}"));
            }
            has_content_type |= k.eq_ignore_ascii_case("content-type");
            req.headers.push(rigel_model::KeyValue::new(k.trim(), v));
        }
        if let Some(b) = a.body.filter(|b| !b.is_empty()) {
            let json = !has_content_type && serde_json::from_str::<Value>(&b).is_ok();
            req.body = if json {
                Body::Json { text: b }
            } else {
                Body::Raw {
                    text: b,
                    content_type: None,
                }
            };
        }
        self.send_one(
            peer,
            call,
            SendOne {
                root: &root,
                anc: &[&c.root],
                req: &req,
                env: a.env.as_deref(),
                agent_vars: a.vars.unwrap_or_default(),
                timeout: a.timeout,
                one_off: true,
            },
            &c,
        )
        .await
    }

    async fn do_delete_item(&self, call: &mut Call, a: DeleteItemArgs) -> Result<Value, String> {
        let root = self.resolve_write_root(a.collection.as_deref())?;
        let project = authoring::project_root(&root);
        let (r, red) = tokio::task::spawn_blocking(move || {
            let red = project_redactor(&project);
            let out = (|| {
                let d = authoring::delete_item(&root, &project, &a.path)?;
                let mut out = json!({
                    "deleted": true,
                    "kind": d.kind,
                    "files": d.files.iter().take(100).collect::<Vec<_>>(),
                    "files_total": d.files.len(),
                    "folders": d.folders,
                });
                if d.files.len() > 100 {
                    out["note"] = json!("file list capped at 100");
                }
                if let Ok(t) = validation::trace_view(&project) {
                    out["traceability"] = validation::trace_brief(&t, &d.verified, &d.files);
                }
                Ok(out)
            })();
            (out, red)
        })
        .await
        .map_err(|e| e.to_string())?;
        call.redactor = red;
        r
    }

    async fn compact(
        &self,
        resp: &HttpResponse,
        display_url: &str,
        redactor: &Redactor,
        policy_cap: Option<usize>,
        req: &Request,
    ) -> Result<Value, String> {
        let meta = ResponseMeta {
            status: resp.status,
            headers: resp
                .headers
                .iter()
                .map(|h| {
                    let v = if is_sensitive_header(&h.key) {
                        "[REDACTED]".to_owned()
                    } else {
                        redactor.mask(&h.value).into_owned()
                    };
                    (h.key.clone(), v)
                })
                .collect(),
            elapsed_us: resp.timing.total_ms * 1000,
            size: resp.body.len() as u64,
        };
        let cache = self.inner.cache.clone();
        let body = resp.body.clone();
        let (r, summary) = {
            let redactor = redactor.clone();
            let ct = resp.header("content-type").map(str::to_owned);
            let cap = policy_cap.unwrap_or(usize::MAX).min(INLINE_BODY_BYTES);
            let meta2 = meta.clone();
            tokio::task::spawn_blocking(move || {
                // Only masked bytes touch the disk cache (same length).
                let masked = redactor.mask_bytes(&body);
                let r = cache.put(&meta2, &masked).map_err(|e| e.to_string())?;
                Ok::<_, String>((r, summarize(&masked, ct.as_deref(), cap)))
            })
            .await
            .map_err(|e| e.to_string())??
        };
        let id = {
            let mut s = self.inner.store.lock().unwrap_or_else(|e| e.into_inner());
            s.counter += 1;
            let id = format!("r{}", s.counter);
            s.map.insert(
                id.clone(),
                Entry {
                    r,
                    redactor: redactor.clone(),
                },
            );
            s.order.push_back(id.clone());
            while s.order.len() > MAX_HANDLES {
                if let Some(old) = s.order.pop_front() {
                    s.map.remove(&old);
                }
            }
            id
        };
        let mut out = json!({
            "response_id": id,
            "status": resp.status,
            "status_text": resp.status_text,
            "time_ms": resp.timing.total_ms,
            "size": resp.body.len(),
            "url": display_url,
            "headers": important_headers(&resp.headers),
        });
        if let Value::Object(m) = summary
            && let Value::Object(o) = &mut out
        {
            o.extend(m);
        }
        if req.scripts.pre_request.is_some() || req.scripts.tests.is_some() {
            out["note"] = json!(
                "this request has scripts; run_request does not execute them (run_collection does)"
            );
        }
        Ok(out)
    }

    /// Run `f` on a blocking thread against the project of `collection`, masking the project's
    /// secret values in the result.
    async fn on_project<F>(
        &self,
        call: &mut Call,
        collection: Option<&str>,
        f: F,
    ) -> Result<Value, String>
    where
        F: FnOnce(&Path) -> Result<Value, String> + Send + 'static,
    {
        let root = self.resolve_write_root(collection)?;
        let project = authoring::project_root(&root);
        let (v, red) = tokio::task::spawn_blocking(move || {
            let red = project_redactor(&project);
            (f(&project), red)
        })
        .await
        .map_err(|e| e.to_string())?;
        call.redactor = red;
        v
    }

    async fn do_create_test_case(
        &self,
        call: &mut Call,
        a: CreateTestCaseArgs,
    ) -> Result<Value, String> {
        let root = self.resolve_write_root(a.collection.as_deref())?;
        let project = authoring::project_root(&root);
        let (r, red) = tokio::task::spawn_blocking(move || {
            let red = project_redactor(&project);
            let out = (|| {
                let tc = validation::TestCase {
                    name: a.name.clone(),
                    instructions: a.instructions.clone(),
                    toml: a.toml.clone(),
                    item: a.item.clone(),
                    verifies: a.validation.verifies.clone(),
                    phase: a.validation.phase.clone(),
                    expected: a.validation.expected.clone(),
                    risk: a.validation.risk.clone(),
                };
                let built = validation::build_test_case(&project, &tc)?;
                let stem = a
                    .file
                    .clone()
                    .or(built.name.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "new-test".into());
                let folder = a.folder.clone().unwrap_or_default();
                let path = if built.manual {
                    authoring::new_manual_path(&root, &folder, &stem)?
                } else {
                    authoring::new_item_path(&root, &folder, &stem)?
                };
                if path.exists() {
                    return Err(format!(
                        "a test already exists at `{}`; use update_item to change it",
                        path.strip_prefix(&root).unwrap_or(&path).display()
                    ));
                }
                let item_rel = rigel_assure::author::rel(&project, &path);
                // Creation order is run order unless `seq` says otherwise.
                let wanted = a
                    .seq
                    .unwrap_or_else(|| validation::next_item_seq(path.parent().unwrap_or(&root)));
                let (text, seq) = validation::with_seq(&built.text, wanted);
                let seq_note = (a.seq.is_some() && a.seq != Some(seq)).then(|| {
                    format!(
                        "`seq` {} was ignored: the item text sets seq = {seq}, which was used",
                        a.seq.unwrap_or(0)
                    )
                });
                // The folder position first, so a failure here leaves no item behind.
                let mut folder_note = None;
                if let Some(order) = a.folder_order {
                    if folder.trim_matches(['/', '\\']).is_empty() {
                        folder_note = Some("folder_order ignored: no folder given".to_owned());
                    } else {
                        rigel_assure::author::set_folder_seq(&root, &folder, order)?;
                    }
                }
                let mut w = authoring::write_items(&root, &[(path, text)], None)
                    .map_err(|v| v.to_string())?;
                w["manual"] = json!(built.manual);
                w["seq"] = json!(seq);
                w["verifies"] = json!(a.validation.verifies);
                if let Some(order) = a.folder_order
                    && folder_note.is_none()
                {
                    w["folder_order"] = json!(order);
                }
                let notes: Vec<String> = folder_note.into_iter().chain(seq_note).collect();
                if !notes.is_empty() {
                    w["warning"] = json!(notes.join("; "));
                }
                if let Ok(t) = validation::trace_view(&project) {
                    w["traceability"] =
                        validation::trace_brief(&t, &a.validation.verifies, &[item_rel]);
                }
                Ok(w)
            })();
            (out, red)
        })
        .await
        .map_err(|e| e.to_string())?;
        call.redactor = red;
        r
    }

    async fn do_run_protocol(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: RunProtocolArgs,
    ) -> Result<Value, String> {
        let root = self.resolve_write_root(a.collection.as_deref())?;
        let project = authoring::project_root(&root);
        let own = project.clone();
        let (cols, envs, red) = tokio::task::spawn_blocking(move || {
            let envs: Vec<String> =
                rigel_model::fs::environment_files(&own.join(rigel_model::fs::ENV_DIR))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(e, _)| e.name)
                    .collect();
            (
                rigel_model::project::find_collections(&own),
                envs,
                project_redactor(&own),
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        call.redactor = red;
        // The run executes every collection's scripts: every one must be trusted.
        let cfg = &self.inner.cfg;
        let untrusted = cfg.trust_for(&root) != Trust::Full
            || cols.iter().any(|c| cfg.trust_for(c) != Trust::Full);
        if untrusted {
            call.decision = "deny: project not trusted".into();
            return Err(format!(
                "run_protocol is only available in trusted projects: a protocol run executes the \
                 test scripts and sends real requests. Ask the user to start the server with \
                 `--trust {}` (rigel mcp install --trust), or to run `rigel protocol run {} \
                 --env {} --tester \"<name>\"` themselves.",
                project.display(),
                project.display(),
                a.env
            ));
        }
        let tester = a.tester.trim().to_owned();
        if tester.is_empty() || tester.len() > 100 || tester.chars().any(char::is_control) {
            return Err(
                "`tester` must be the name of the person responsible for this run (1 to 100 \
                 characters)"
                    .into(),
            );
        }
        if !envs.contains(&a.env) {
            return Err(format!(
                "no environment {:?} (available: {})",
                a.env,
                envs.join(", ")
            ));
        }
        if let Some(f) = &a.folder
            && (f.contains("..") || std::path::Path::new(f).is_absolute())
        {
            return Err("`folder` must be inside the project (no `..`)".into());
        }
        let (name, version, _) = client_identity(peer);
        let prompt = format!(
            "Run the validation protocol of {} in environment `{}` as tester \"{}\"? Rigel will \
             send the project's test requests, including data-changing requests (POST, PUT, \
             PATCH, DELETE), database writes and message publishes (production stays \
             read-only), run the test scripts and write an evidence folder under .rigel/evidence. Requested by the MCP client {}.",
            project.display(),
            a.env,
            tester,
            name
        );
        match peer.elicit::<Approval>(prompt).await {
            Ok(Some(ap)) if ap.approve => call.decision = "confirm: approved".into(),
            Ok(_) | Err(ElicitationError::UserDeclined | ElicitationError::UserCancelled) => {
                call.decision = "confirm: declined".into();
                return Err("the human declined this protocol run".into());
            }
            Err(_) => {
                call.decision = "confirm: unavailable".into();
                return Err(format!(
                    "run_protocol needs the user's approval in the chat, and this client cannot \
                     ask (no elicitation support); refused. Ask the user to run \
                     `rigel protocol run {} --env {} --tester \"<name>\"` themselves.",
                    project.display(),
                    a.env
                ));
            }
        }
        let agent = self.policy(&root).await?;
        let p2 = project.clone();
        let governance = tokio::task::spawn_blocking(move || load_governance(&p2))
            .await
            .map_err(|e| e.to_string())??;
        let hook = Arc::new(AgentProtocolPolicy::new(agent, governance));
        let mut o = rigel_assure::protocol::ProtocolOptions::new(project.clone(), tester);
        o.environment = Some(a.env.clone());
        o.folder = a.folder.clone();
        o.trust = Trust::Full;
        o.http = self.inner.http.clone();
        o.policy = Some(hook.clone());
        o.protocols = Some(Arc::new(rigel_assure::protocols::Protocols));
        o.executed_via = Some(format!(
            "mcp:{name} {version} session {}",
            self.inner.session
        ));
        let run = off_thread(move || rigel_assure::protocol::run_protocol(o)).await??;
        Ok(validation::protocol_view(&run, &project, &hook.refusals()))
    }

    /// A served collection by name/path, or a collection folder of a served collection's
    /// project given relative to the project root.
    fn resolve_write_root(&self, name: Option<&str>) -> Result<PathBuf, String> {
        let first = self.resolve_root(name);
        let (Err(e), Some(n)) = (&first, name) else {
            return first;
        };
        for served in &self.collections() {
            let project = authoring::project_root(served);
            let cand = project.join(n.trim_matches(['/', '\\']));
            if !n.contains("..")
                && cand.join(rigel_model::fs::COLLECTION_FILE).is_file()
                && rigel_model::portable::is_within(&cand, &project)
            {
                return Ok(cand);
            }
        }
        Err(e.clone())
    }

    async fn do_write_item(
        &self,
        call: &mut Call,
        collection: Option<&str>,
        target: WriteTarget,
        toml_text: Option<String>,
        item: Option<Value>,
    ) -> Result<Value, String> {
        let root = self.resolve_write_root(collection)?;
        let project = authoring::project_root(&root);
        let r = tokio::task::spawn_blocking(move || {
            let red = project_redactor(&project);
            let text = authoring::item_text(toml_text.as_deref(), item.as_ref())?;
            let path = match target {
                WriteTarget::New { folder, file } => {
                    let stem = file
                        .or_else(|| authoring::name_of(&text))
                        .filter(|s| !s.trim().is_empty())
                        // Unparsable text still gets a path, so validation can report why.
                        .unwrap_or_else(|| "new-item".into());
                    let p = if authoring::is_manual_text(&text) {
                        authoring::new_manual_path(&root, &folder, &stem)?
                    } else {
                        authoring::new_item_path(&root, &folder, &stem)?
                    };
                    if p.exists() {
                        return Err(format!(
                            "an item already exists at `{}`; use update_item to change it",
                            p.strip_prefix(&root).unwrap_or(&p).display()
                        ));
                    }
                    p
                }
                WriteTarget::Existing(rel) => authoring::existing_item_path(&root, &rel)?,
            };
            Ok((authoring::write_items(&root, &[(path, text)], None), red))
        })
        .await
        .map_err(|e| e.to_string())??;
        call.redactor = r.1;
        r.0.map_err(|v| v.to_string())
    }

    async fn do_test_connection(
        &self,
        call: &mut Call,
        a: TestConnectionArgs,
    ) -> Result<Value, String> {
        use crate::connections::{self, Place};
        let root = self.resolve_root(a.collection.as_deref())?;
        if self.inner.cfg.trust_for(&root) != Trust::Full {
            call.decision = "deny: project not trusted".into();
            return Err(
                "test_connection reaches the project's databases and brokers, so it is only \
                 available in trusted projects (the user starts the server with --trust-project)"
                    .into(),
            );
        }
        let project = authoring::project_root(&root);
        let env_name = env_for(&root, a.env.as_deref());
        call.env = env_name.clone();
        let (place, _path, table) = connections::find(&project, &a.name, a.family.as_deref())?;
        let kind = table
            .get("kind")
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let c = self.load(&root).await?;
        let mut scopes = build_scopes(&root, &c, env_name.as_deref(), &BTreeMap::new())?;
        let _resolver = resolve_refs(&mut scopes, Trust::Full).await?;
        call.redactor = scopes.redactor.clone();
        let policy = self.policy(&root).await?;
        // A connection the agent wrote or redirected this session must not log in with the
        // user's stored secret somewhere new: same session-start hosts as runs (RIGEL-AUDIT-072).
        let hosts = if policy.restricts_hosts() {
            None
        } else {
            self.inner.baseline.get(&root).cloned()
        };
        let guard = Arc::new(McpGuard {
            policy,
            env: env_name.clone(),
            approved: BTreeSet::new(),
            scope: Mutex::new(WriteScope::default()),
            denials: Mutex::new(Vec::new()),
            hosts,
        });
        // The governance policy judges the connection too (RIGEL-AUDIT-101).
        let governance = self.governance(&root).await?;
        // The TCP probe asks the governance guard on its own, as the desktop connection Test
        // does (`connect`, judged as GET, then the dialed addresses).
        let gov_guard: Option<Arc<dyn SendGuard>> = governance.clone().map(|p| {
            Arc::new(rigel_policy::PolicyGuard::new(
                p,
                env_name.clone(),
                Some(c.meta.name.clone()),
            )) as Arc<dyn SendGuard>
        });
        let send_guard = governed(guard.clone(), governance, env_name.clone(), &c.meta.name);
        let t0 = Instant::now();
        let mut out = match place {
            Place::Database => {
                let name = a.name.clone();
                let hub_env = scopes.env.clone();
                let overrides = scopes.conn_overrides.clone();
                let hub_root = root.clone();
                let hub_guard: Arc<dyn SendGuard> = send_guard.clone();
                let r = off_thread(move || async move {
                    let (db, msgs) = rigel_hubs::build_hubs(&rigel_hubs::HubInputs {
                        dir: &hub_root,
                        environment: hub_env.as_ref(),
                        overrides: &overrides,
                        run_values: &VarMap::new(),
                        production: false,
                        allow_prod_writes: false,
                        allow_prod_publish: false,
                        guard: Some(hub_guard),
                        store: None,
                    });
                    if let Some(m) = msgs {
                        m.close_all().await;
                    }
                    let Some(db) = db else {
                        return Err(
                            "the project's database connections could not be loaded".to_owned()
                        );
                    };
                    let r = db
                        .run(json!({"conn": name, "op": "ping"}), Duration::from_secs(15))
                        .await;
                    db.close_all().await;
                    r
                })
                .await?;
                match r {
                    Ok(_) => json!({"ok": true, "checked": "connected, logged in and pinged"}),
                    Err(e) => {
                        json!({"ok": false, "checked": "connect, log in and ping", "error": e})
                    }
                }
            }
            Place::Other(_) => {
                let mut t = table.clone();
                let vars = scopes.vars.clone();
                rigel_model::connection::interpolate_table(&mut t, &|s| interpolate(s, &vars));
                let addrs = connections::addresses(&kind, &t);
                if addrs.is_empty() {
                    json!({
                        "ok": Value::Null,
                        "checked": "nothing",
                        "note": "the file names no host to reach (a cloud default endpoint, or a \
                                 variable the environment does not set); run an item that uses \
                                 the connection to check it",
                    })
                } else {
                    let mut results = Vec::new();
                    let mut all_open = true;
                    for (h, p) in addrs {
                        // A TCP probe sends no credentials: only the policy's host rules
                        // apply (the database branch logs in, so it is held to the
                        // session-start hosts).
                        let url = rigel_hubs::endpoints::connect_url(&h, p);
                        if let Err(e) = guard.check("TCP", &url) {
                            call.decision = format!("deny: {e}");
                            return Err(e);
                        }
                        let one = [(h.clone(), p)];
                        let gov_check = async {
                            rigel_hubs::endpoints::check_connect(
                                gov_guard.as_deref(),
                                &a.name,
                                &one,
                            )?;
                            rigel_hubs::endpoints::check_dialed(
                                gov_guard.as_deref(),
                                &a.name,
                                &one,
                                || Ok(one.to_vec()),
                                &Default::default(),
                            )
                            .await
                        };
                        if let Err(e) = gov_check.await {
                            call.decision = format!("deny: {e}");
                            return Err(e);
                        }
                        let r = rigel_engine::checks::tcp(&h, p, Duration::from_secs(5)).await;
                        all_open &= r.open;
                        results.push(json!({"host": h, "port": p, "status": r.status}));
                    }
                    json!({
                        "ok": all_open,
                        "checked": "TCP reachability of the addresses in the file (no login)",
                        "addresses": results,
                    })
                }
            }
        };
        out["name"] = json!(a.name);
        out["kind"] = json!(kind);
        out["family"] = json!(place.dir());
        out["environment"] = json!(env_name);
        out["ms"] = json!(t0.elapsed().as_millis() as u64);
        Ok(out)
    }

    async fn do_cross_test(&self, call: &mut Call, a: CrossTestArgs) -> Result<Value, String> {
        let root = self.resolve_write_root(a.collection.as_deref())?;
        let project = authoring::project_root(&root);
        let r = tokio::task::spawn_blocking(move || {
            let red = project_redactor(&project);
            let spec = authoring::CrossTestSpec {
                folder: a.folder,
                name: a.name,
                steps: a.steps,
            };
            let mut extras = rigel_assure::author::CrossExtras {
                folder_seq: a.folder_order,
                ..Default::default()
            };
            let mut links = Vec::new();
            if let Some(v) = &a.validation {
                match validation::check_links(
                    &project,
                    &v.verifies,
                    &v.phase,
                    &v.expected,
                    v.risk.as_deref(),
                ) {
                    Ok(x) => {
                        links = v.verifies.clone();
                        extras.validation = Some(x);
                    }
                    Err(e) => return (Err(json!({"written": false, "error": e})), red),
                }
            }
            let mut out = rigel_assure::author::create_cross_test_with(&root, &spec, &extras);
            if let (Ok(w), true) = (out.as_mut(), extras.validation.is_some())
                && let Ok(t) = validation::trace_view(&project)
            {
                let paths: Vec<String> = w["paths"]
                    .as_array()
                    .map(|p| {
                        p.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                w["traceability"] = validation::trace_brief(&t, &links, &paths);
            }
            (out, red)
        })
        .await
        .map_err(|e| e.to_string())?;
        call.redactor = r.1;
        r.0.map_err(|v| match v.get("error").and_then(Value::as_str) {
            Some(e) if v.get("problems").is_none() => e.to_owned(),
            _ => v.to_string(),
        })
    }

    /// `prove`: a passing run, then one run per fault, all through [`Self::execute_with`]
    /// (policy, guards and masking as for `run`).
    async fn do_prove(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: ProveArgs,
    ) -> Result<Value, String> {
        let root = self.resolve_root(a.collection.as_deref())?;
        if self.inner.cfg.trust_for(&root) != Trust::Full {
            return Err("prove runs the test scripts: serve this project with --trust".into());
        }
        let c = self.load(&root).await?;
        if let Some(n) = env_for(&root, a.env.as_deref())
            && let Some(e) = c.environment(&n)
        {
            rigel_assure::prove::refuse_production(Some(e))?;
        }
        let scope = a
            .path
            .as_deref()
            .map(|p| p.trim().trim_matches(['/', '\\']).replace('\\', "/"))
            .unwrap_or_default();
        let args = RunCollectionArgs {
            collection: a.collection.clone(),
            folder: (!scope.is_empty()).then(|| scope.clone()),
            env: a.env.clone(),
            iterations: Some(1),
            vars: None,
        };
        let max = a.max_faults.unwrap_or(40).clamp(1, 100);
        let base = self
            .execute_with(
                peer,
                call,
                &args,
                ExecExtra {
                    replays: max + 1,
                    ..ExecExtra::default()
                },
            )
            .await?;
        if let Err(report) = rigel_assure::prove::check_baseline(&base.summary) {
            return serde_json::to_value(&report).map_err(|e| e.to_string());
        }
        let mutants = rigel_assure::prove::plan(&c, &scope);
        let not_tried = mutants.len().saturating_sub(max);
        let mut judge = rigel_assure::prove::Judge::default();
        judge.unchecked(&c, &scope);
        for m in mutants.into_iter().take(max) {
            let ex = self
                .execute_with(
                    peer,
                    call,
                    &args,
                    ExecExtra {
                        over: Some((m.collection, m.response_fault)),
                        confirmed: true,
                        writes_given: Some(base.scope.clone()),
                        replays: 0,
                    },
                )
                .await?;
            judge.record(m.info, &ex.summary);
        }
        let report = judge.finish(not_tried);
        let mut out = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        out["ok"] = json!(report.ok());
        Ok(out)
    }

    /// The collection root and path inside it for a `path` given relative to the
    /// collection (or empty for the whole collection).
    fn scope_of(
        &self,
        collection: Option<&str>,
        path: Option<&str>,
    ) -> Result<(PathBuf, String), String> {
        let root = self.resolve_write_root(collection)?;
        let scope = path
            .map(|p| p.trim().trim_matches(['/', '\\']).replace('\\', "/"))
            .unwrap_or_default();
        if scope.split('/').any(|s| s == "..") {
            return Err("`path` must stay inside the collection".into());
        }
        Ok((root, scope))
    }

    /// Run a folder, an item or the collection with policy checks, the run's `pm.db` /
    /// `pm.messages` backends and masking set up; shared by `run_collection` and `run`.
    async fn execute(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: &RunCollectionArgs,
    ) -> Result<Executed, String> {
        self.execute_with(peer, call, a, ExecExtra::default()).await
    }

    /// [`Self::execute`] with a collection given in memory and a response hook (`prove`'s
    /// faults), a confirmation a human already gave and the writes they approved.
    async fn execute_with(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: &RunCollectionArgs,
        x: ExecExtra,
    ) -> Result<Executed, String> {
        let ExecExtra {
            over,
            confirmed,
            writes_given,
            replays,
        } = x;
        let root = self.resolve_root(a.collection.as_deref())?;
        // The environment the run really uses (the project's selected one when none is
        // named): policy, the prompt and the guard all see this one.
        let env_name = env_for(&root, a.env.as_deref());
        call.env = env_name.clone();
        let (c, response_fault) = match over {
            Some((c, f)) => (c, f),
            None => (self.load(&root).await?, None),
        };
        let agent_vars = a.vars.clone().unwrap_or_default();
        check_agent_vars(&agent_vars)?;
        let mut scopes = build_scopes(&root, &c, env_name.as_deref(), &agent_vars)?;
        let resolver = resolve_refs(&mut scopes, self.inner.cfg.trust_for(&root)).await?;
        call.redactor = scopes.redactor.clone();
        let policy = self.policy(&root).await?;
        // The project's governance policy, as `rigel run` applies it: the whole run refused
        // up front when it forbids it, then every send judged (RIGEL-AUDIT-101).
        let governance = self.governance(&root).await?;
        if let Some(g) = &governance {
            crate::protocol::preflight(g, &c, scopes.env.as_ref())?;
        }
        let iterations = a.iterations.unwrap_or(1).clamp(1, 1000);
        // Folder fixtures (ADR 0048): the session's, reset, or fresh ones for this run.
        let mut fixtures = self
            .inner
            .fixtures
            .for_run(&root, a.folder.as_deref(), self.inner.cfg.trust_for(&root))
            .await?;

        let selected: Vec<_> = c
            .flatten()
            .into_iter()
            .filter(|(anc, item)| match &a.folder {
                None => true,
                Some(sel) => {
                    item.path == *sel
                        || item.request.name == *sel
                        || anc.iter().skip(1).any(|f| f.path == *sel || f.name == *sel)
                }
            })
            .collect();
        if selected.is_empty() {
            return Err("nothing matches `folder`".into());
        }
        let auths: Vec<&Auth> = selected
            .iter()
            .map(|(anc, item)| Collection::effective_auth(anc, &item.request))
            .collect();
        check_auth_overrides(&auths, &scopes.saved_vars, &agent_vars)?;
        // Pre-flight every request the run would send.
        let mut confirm: Option<String> = None;
        // Confirmation prompts the human approves with this run; a script's
        // own sends that need any other confirmation are refused.
        let mut approved: BTreeSet<String> = BTreeSet::new();
        // Data-changing items of this run (HTTP writes, database writes, publishes, ...).
        let mut write_actions: Vec<WriteAction> = Vec::new();
        let mut script_flags = ScriptWrites::default();
        for (anc, item) in &selected {
            let url = resolve_url(&script_view(&item.request).url, &scopes.vars);
            let saved_url = resolve_url(&script_view(&item.request).url, &scopes.saved_vars);
            Self::check_origin_change(&policy, &saved_url, &url, !agent_vars.is_empty()).map_err(
                |e| {
                    call.decision = format!("deny: {e}");
                    format!("blocked by agent policy: {e}")
                },
            )?;
            let method = interpolate(&item.request.method, &scopes.vars).to_uppercase();
            let headers: Vec<(String, String)> = item
                .request
                .headers
                .iter()
                .filter(|h| h.enabled)
                .map(|h| {
                    (
                        interpolate(&h.key, &scopes.vars),
                        interpolate(&h.value, &scopes.vars),
                    )
                })
                .collect();
            let flags = ScriptWrites::of_scripts(&item.request.scripts).with_folders(anc);
            script_flags.send |= flags.send;
            script_flags.db |= flags.db;
            script_flags.publish |= flags.publish;
            for w in writes::writes_of(&item.request, &method, &headers, &url, flags) {
                write_actions.extend(std::iter::repeat_n(w, iterations as usize));
            }
            match policy.decide_url(env_name.as_deref(), &method, &url) {
                Decision::Allow => {}
                d @ Decision::Deny(_) => {
                    self.enforce(peer, call, d).await?;
                    return Err("blocked by agent policy".into());
                }
                Decision::Confirm(p) => {
                    approved.insert(p.clone());
                    confirm = Some(p);
                }
            }
            let resolved =
                auth::resolve(Collection::effective_auth(anc, &item.request), &scopes.vars);
            for u in auth_urls(&resolved) {
                // The run fetches tokens before its guard sees a URL, so the token endpoint
                // is held to the session-start hosts here (RIGEL-AUDIT-003).
                if !policy.restricts_hosts()
                    && let Some(hosts) = self.inner.baseline.get(&root)
                {
                    Self::origin_known(&hosts.http, &policy, &u).map_err(|e| {
                        call.decision = format!("deny: {e}");
                        format!("blocked by agent policy: {e}")
                    })?;
                }
                let d = policy.decide_url(env_name.as_deref(), "POST", &u);
                if let d @ Decision::Deny(_) = d {
                    self.enforce(peer, call, d).await?;
                    return Err("blocked by agent policy".into());
                }
            }
        }
        if let Some(p) = confirm
            && !confirmed
        {
            let n = selected.len();
            self.enforce(
                peer,
                call,
                Decision::Confirm(format!("{p} (run of {n} request(s) x {iterations})")),
            )
            .await?;
        }
        self.take_rate(&policy, selected.len() * iterations as usize)
            .inspect_err(|e| call.decision = format!("deny: {e}"))?;
        // One question for the whole run, with how many writes it contains.
        // `--allow-agent-writes` does not cover a production environment (RIGEL-AUDIT-004).
        let production = scopes
            .env
            .as_ref()
            .is_some_and(rigel_model::env::is_production_env);
        let flag = self.inner.cfg.allow_agent_writes && !production;
        let scope = if let Some(given) = writes_given {
            given
        } else if flag || write_actions.is_empty() {
            WriteScope::of(&write_actions, flag).with_script_flags(&script_flags)
        } else {
            let what = if selected.len() == 1 {
                "This run".to_owned()
            } else {
                format!("This run of {} request(s)", selected.len())
            };
            let what = match replays {
                0 | 1 => what,
                n => format!(
                    "{what} (prove may send these writes up to {n} times, once per fault run)"
                ),
            };
            self.approve_writes(
                peer,
                call,
                &write_actions,
                env_name.as_deref(),
                production,
                &what,
            )
            .await?;
            WriteScope::of(&write_actions, false).with_script_flags(&script_flags)
        };
        // A prove baseline is approved for its replays: every fault run gets a fresh budget.
        let scope = if replays > 1 {
            scale_scope(scope, replays)
        } else {
            scope
        };
        let initial_scope = scope.clone();

        // Scripts run, but every network send they cause (the request itself
        // after script edits, redirect hops, `pm.sendRequest`) is checked
        // against the policy at send time.
        let guard = Arc::new(McpGuard {
            policy: policy.clone(),
            env: env_name.clone(),
            approved,
            scope: Mutex::new(scope),
            denials: Mutex::new(Vec::new()),
            // Same rule as run_request: hold saved requests to the session-start hosts when
            // the project existed then and no `allowed_hosts` policy decides hosts.
            hosts: if policy.restricts_hosts() {
                None
            } else {
                self.inner.baseline.get(&root).cloned()
            },
        });
        let send_guard = governed(guard.clone(), governance, env_name.clone(), &c.meta.name);
        let opts = RunOptions {
            guard: Some(send_guard.clone()),
            environment: scopes.env.clone(),
            environment_overrides: scopes.env_overrides.clone(),
            iterations,
            only: a.folder.clone(),
            base_dir: root.clone(),
            interactive: false,
            trust: self.inner.cfg.trust_for(&root),
            secret_resolver: resolver.map(|r| r as Arc<dyn rigel_engine::SecretResolver>),
            response_fault,
            run_values: fixtures.run_values.iter().cloned().collect(),
            capture: fixtures.capture.clone(),
            ..Default::default()
        };
        let runner = Runner::new(self.inner.http.clone(), Engines::default());
        let c2 = c.clone();
        let hub_env = scopes.env.clone();
        let hub_overrides = scopes.conn_overrides.clone();
        let hub_root = root.clone();
        let hub_guard: Arc<dyn SendGuard> = send_guard.clone();
        let (summary, runtime) = off_thread(move || async move {
            let mut opts = opts;
            // `pm.db`, `pm.messages` and db/message items: the same backends as `rigel run`.
            // Production stays guarded: writes and publishes there are never allowed here.
            // Only trusted (`--trust`) projects reach their databases and brokers: a cloned
            // repository must not point an agent at the user's credentials.
            let trusted = matches!(opts.trust, Trust::Full);
            let (db, msgs) = if !trusted {
                (None, None)
            } else {
                rigel_hubs::build_hubs(&rigel_hubs::HubInputs {
                    dir: &hub_root,
                    environment: hub_env.as_ref(),
                    overrides: &hub_overrides,
                    run_values: &VarMap::new(),
                    production: false,
                    allow_prod_writes: false,
                    allow_prod_publish: false,
                    guard: Some(hub_guard),
                    store: None,
                })
            };
            opts.db = db.clone().map(|h| h as Arc<dyn rigel_script::DbService>);
            opts.messages = msgs
                .clone()
                .map(|h| h as Arc<dyn rigel_script::MessageService>);
            let out = runner.run_full(&c2, &opts, |_| {}).await;
            if let Some(d) = db {
                d.close_all().await;
            }
            if let Some(m) = msgs {
                m.close_all().await;
            }
            out
        })
        .await?;
        let denials = std::mem::take(&mut *guard.denials.lock().unwrap_or_else(|e| e.into_inner()));
        if let Some(first) = denials.first() {
            call.decision = format!("deny: {first}");
        }
        call.redactor
            .extend(runtime.secrets.iter().map(String::as_str));
        for h in &runtime.wire_headers {
            if is_sensitive_header(&h.key) {
                call.redactor.add(&h.value);
                if let Some((_, rest)) = h.value.split_once(' ') {
                    call.redactor.add(rest);
                }
            }
        }

        // Secrets created or changed at run time (scripts, token flows).
        let sv = &summary.variables;
        let before = &scopes.vars;
        let flagged: BTreeSet<&str> = scopes
            .env
            .iter()
            .flat_map(|e| &e.variables)
            .filter(|v| v.secret)
            .map(|v| v.key.as_str())
            .collect();
        for (after, was) in [
            (&sv.environment, &before.environment),
            (&sv.data, &before.data),
            (&sv.local, &before.local),
        ] {
            for (k, v) in after {
                let changed = was.get(k) != Some(v);
                if flagged.contains(k.as_str()) || (changed && is_secret_key(k)) {
                    call.redactor.add(v);
                }
            }
        }

        // `<project> / <env>` in the result (ADR 0030); a small file read, off this thread.
        let mut summary = summary;
        let r2 = root.clone();
        summary.project =
            tokio::task::spawn_blocking(move || rigel_engine::scope::project_name(&r2))
                .await
                .ok();
        fixtures.finish().await;
        let mut warnings = runtime.warnings;
        warnings.extend(fixtures.note.take());
        Ok(Executed {
            scope: initial_scope,
            summary,
            denials,
            warnings,
            fixtures: fixtures.lines(),
        })
    }

    async fn do_run_collection(
        &self,
        peer: &Peer<RoleServer>,
        call: &mut Call,
        a: &RunCollectionArgs,
    ) -> Result<Value, String> {
        let Executed {
            summary,
            denials,
            warnings,
            fixtures,
            ..
        } = self.execute(peer, call, a).await?;
        let all_failed: Vec<_> = summary.results.iter().filter(|r| r.failed()).collect();
        let failures: Vec<Value> = all_failed
            .iter()
            .take(MAX_FAILURES)
            .map(|r| {
                json!({
                    "iteration": r.iteration,
                    "path": shape::head(&r.path, 300),
                    "method": shape::head(&r.method, 20),
                    "url": shape::head(&redact_url(&r.url), 300),
                    "status": r.status,
                    "error": r.error.as_deref().map(|e| shape::head(e, 500)),
                    "failed_tests": r.tests.iter().filter(|t| t.status == TestStatus::Failed).take(20)
                        .map(|t| json!({"name": shape::head(&t.name, 200),
                                        "error": t.error.as_deref().map(|e| shape::head(e, 300))}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let s = &summary.stats;
        let restricted_notes = warnings;
        let mut out = json!({
            "collection": summary.collection,
            "environment": summary.environment,
            "scope": summary.scope_label(),
            "ok": summary.success(),
            "requests": s.requests,
            "requests_failed": s.requests_failed,
            "requests_skipped": s.requests_skipped,
            "tests": {"passed": s.tests_passed, "failed": s.tests_failed, "skipped": s.tests_skipped},
            "duration_ms": summary.duration_ms,
            "failures": failures,
            "failures_total": all_failed.len(),
            "failures_truncated": all_failed.len() > failures.len(),
            "policy_denials": denials.iter().take(10).collect::<Vec<_>>(),
        });
        if !restricted_notes.is_empty() {
            // Untrusted collection: say what was not done instead of passing silently.
            out["incomplete"] = json!(true);
            out["warnings"] = json!(restricted_notes);
        }
        if !fixtures.is_empty() {
            out["fixtures"] = json!(fixtures);
        }
        Ok(out)
    }
}

/// Where `create_item` / `update_item` write.
enum WriteTarget {
    New {
        folder: String,
        file: Option<String>,
    },
    Existing(String),
}

/// A masker holding every secret value the project's environment files hold (secret
/// variables and credential-named ones), for authoring results.
fn project_redactor(project: &Path) -> Redactor {
    let mut r = Redactor::new();
    let dir = project.join(rigel_model::fs::ENV_DIR);
    for d in [dir.clone(), dir.join(rigel_model::project::LOCAL_ENV_DIR)] {
        for (e, _) in rigel_model::fs::environment_files(&d).unwrap_or_default() {
            for v in &e.variables {
                if (v.secret || is_secret_key(&v.key)) && literal(&v.value) {
                    r.add(&v.value);
                }
            }
        }
    }
    r
}

/// One entry per executed item: what was sent, whether it passed, why not, and its output.
fn run_view(ex: &Executed) -> Value {
    let s = &ex.summary;
    let steps: Vec<Value> = s
        .results
        .iter()
        .take(200)
        .enumerate()
        .map(|(i, r)| {
            let failed: Vec<Value> = r
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Failed)
                .take(20)
                .map(|t| {
                    json!({"test": shape::head(&t.name, 200),
                           "error": t.error.as_deref().map(|e| shape::head(e, 400))})
                })
                .collect();
            let passed = r
                .tests
                .iter()
                .filter(|t| t.status == TestStatus::Passed)
                .count();
            let output: Vec<String> = r
                .console
                .iter()
                .rev()
                .take(20)
                .rev()
                .map(|c| shape::head(&format!("{}: {}", c.level, c.message), 300).to_owned())
                .collect();
            let timeline: Vec<Value> = r
                .steps
                .iter()
                .take(20)
                .map(|st| {
                    json!({"kind": st.kind, "name": st.name, "target": shape::head(&redact_url(&st.target), 300),
                           "ok": st.ok, "outcome": shape::head(&st.outcome, 200)})
                })
                .collect();
            let sent = if r.method.is_empty() {
                redact_url(&r.url)
            } else {
                format!("{} {}", r.method, redact_url(&r.url))
            };
            json!({
                "step": i + 1,
                "path": r.path,
                "name": r.name,
                "ok": !r.failed(),
                "skipped": r.skipped,
                "sent": shape::head(&sent, 400),
                "status": r.status,
                "time_ms": r.time_ms,
                "tests": {"passed": passed, "failed": r.tests.len() - passed},
                "failed": failed,
                "error": r.error.as_deref().map(|e| shape::head(e, 500)),
                "output": output,
                "timeline": timeline,
            })
        })
        .collect();
    let mut out = json!({
        "ok": s.success(),
        "environment": s.environment,
        "scope": s.scope_label(),
        "steps": steps,
        "duration_ms": s.duration_ms,
        "policy_denials": ex.denials.iter().take(10).collect::<Vec<_>>(),
    });
    if !ex.warnings.is_empty() {
        out["incomplete"] = json!(true);
        out["warnings"] = json!(ex.warnings);
    }
    if !ex.fixtures.is_empty() {
        out["fixtures"] = json!(ex.fixtures);
    }
    out
}

/// What [`RigelMcp::execute`] returns.
/// What a caller of `execute_with` can add to a plain run.
#[derive(Default)]
struct ExecExtra {
    /// A collection given in memory and a response hook (`prove`'s faults).
    over: Option<(Collection, Option<Arc<dyn rigel_engine::ResponseFault>>)>,
    /// A human already approved this run's confirmation prompt.
    confirmed: bool,
    /// The writes a human already approved (no new question).
    writes_given: Option<WriteScope>,
    /// How many times `prove` may replay the approved writes (0: not a prove baseline).
    replays: usize,
}

/// `scope` with every HTTP budget multiplied by `n` (a prove baseline's replays).
fn scale_scope(mut s: WriteScope, n: usize) -> WriteScope {
    for v in s.http.values_mut() {
        *v = v.saturating_mul(n);
    }
    s.publish = s.publish.saturating_mul(n);
    s
}

struct Executed {
    /// What this run was approved to write, as it was before the run (a fresh budget).
    scope: WriteScope,
    summary: rigel_engine::RunSummary,
    denials: Vec<String>,
    warnings: Vec<String>,
    /// Fixtures the run used, one line each (started and stopped, or reset).
    fixtures: Vec<String>,
}

/// Checks every send a run makes (including script-driven ones) against the
/// agent policy.
#[derive(Debug)]
pub(crate) struct McpGuard {
    pub(crate) policy: EffectivePolicy,
    pub(crate) env: Option<String>,
    pub(crate) approved: BTreeSet<String>,
    /// What the person approved this run to write; every write send takes from it.
    pub(crate) scope: Mutex<WriteScope>,
    pub(crate) denials: Mutex<Vec<String>>,
    /// Session-start places sends must stay on: HTTP sends on `http`, connections and
    /// non-HTTP items on `endpoints` (`None`: no such check, e.g. an `allowed_hosts` policy
    /// decides hosts, or the project was created this session).
    pub(crate) hosts: Option<SessionHosts>,
}

impl McpGuard {
    fn deny(&self, what: &str, url: &str, why: String) -> String {
        let mut d = self.denials.lock().unwrap_or_else(|e| e.into_inner());
        d.push(format!("{what} {}: {why}", redact_url(url)));
        why
    }

    fn scope(&self) -> std::sync::MutexGuard<'_, WriteScope> {
        self.scope.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One HTTP send (or probe); `read` when its content was classified as a read.
    fn check_send(&self, method: &str, url: &str, read: bool) -> Result<(), String> {
        // DNS, TCP and TLS probes (pm.dns/pm.tcp/pm.tls, test_connection) send no data:
        // only the policy's host rules apply to them.
        let probe = matches!(method, "DNS" | "TCP" | "TLS");
        // A real HTTP send stays on the session-start hosts (RIGEL-AUDIT-003).
        if !probe && let Some(hosts) = &self.hosts {
            RigelMcp::origin_known(&hosts.http, &self.policy, url)
                .map_err(|e| self.deny(method, url, e))?;
        }
        // A real HTTP send: a data-changing one must be inside what was approved.
        // A POST classified as a read is not a write (ADR 0047).
        if !probe && !read && writes::http_is_write(method) && !self.scope().take_http(method, url)
        {
            return Err(self.deny(
                method,
                url,
                "this data-changing send was not approved for this run (another method or \
                 host than the prompt named, or more sends than it listed); a POST counts as \
                 a read only when it is a GraphQL query or a SQL read to a known statement API"
                    .to_owned(),
            ));
        }
        self.policy_check(method, url)
    }

    /// The agent policy for one send (`method` is an HTTP method or a legacy operation name).
    fn policy_check(&self, method: &str, url: &str) -> Result<(), String> {
        let why = match self.policy.decide_url(self.env.as_deref(), method, url) {
            Decision::Allow => return Ok(()),
            Decision::Deny(r) => r,
            Decision::Confirm(p) if self.approved.contains(&p) => return Ok(()),
            Decision::Confirm(_) => {
                "needs human confirmation that was not granted for this run".to_owned()
            }
        };
        Err(self.deny(method, url, why))
    }
}

impl SendGuard for McpGuard {
    fn check(&self, method: &str, url: &str) -> Result<(), String> {
        self.check_send(method, url, false)
    }

    fn check_request(
        &self,
        method: &str,
        url: &str,
        headers: &[rigel_script::Header],
        body: Option<&[u8]>,
    ) -> Result<(), String> {
        // ADR 0047: a POST whose content is a read (a GraphQL query, a SQL read to a known
        // statement API) needs no write approval, as a GET does not.
        let read = writes::http_is_write(method)
            && writes::classified_read(method, url, headers, body).is_some();
        self.check_send(method, url, read)
    }

    fn check_op(&self, op: &str, target: &str) -> Result<(), String> {
        match op {
            "publish" => {
                if !self.scope().take_publish() {
                    return Err(self.deny(
                        "PUBLISH",
                        target,
                        "publishing was not approved for this run".to_owned(),
                    ));
                }
                self.policy_check("PUBLISH", target)
            }
            "db-write" => {
                if self.scope().db_ok() {
                    Ok(())
                } else {
                    Err(self.deny(
                        "DB-WRITE",
                        target,
                        "database writes were not approved for this run".to_owned(),
                    ))
                }
            }
            // Opening a database or broker connection: it stays on the session-start hosts
            // (a rewritten connection file or `{{db_host}}` cannot carry the saved password
            // elsewhere), and the policy's host rules apply (RIGEL-AUDIT-018/072).
            "connect" => {
                self.known_endpoint("CONNECT", target)?;
                self.policy_check("TCP", target)
            }
            // Whether a connection may skip TLS certificate checks: the agent policy has no
            // such rule; its host was judged by the op before it, and the governance guard
            // judges `forbid_insecure_tls` (RIGEL-AUDIT-099).
            "connect-insecure" => Ok(()),
            // A GraphQL schema fetch is an HTTP send: it stays on the session-start HTTP
            // origins, like `check`.
            "introspect" => {
                if let Some(hosts) = &self.hosts {
                    RigelMcp::origin_known(&hosts.http, &self.policy, target)
                        .map_err(|e| self.deny("INTROSPECT", target, e))?;
                }
                self.policy_check("INTROSPECT", target)
            }
            // A non-HTTP item: classified and approved up front; its address (WebSocket URL,
            // gRPC target) stays on the session-start hosts too.
            other => {
                let label = rigel_engine::single::legacy_op_name(other);
                self.known_endpoint(&label, target)?;
                self.policy_check(&label, target)
            }
        }
    }
}

impl McpGuard {
    /// With session-start hosts, refuse a non-HTTP `target` whose host and port are not
    /// among the connection endpoints (nor allowed by an `allowed_hosts` policy); an HTTP
    /// origin alone does not count (RIGEL-AUDIT-082).
    fn known_endpoint(&self, label: &str, target: &str) -> Result<(), String> {
        let Some(hosts) = &self.hosts else {
            return Ok(());
        };
        RigelMcp::endpoint_known(&hosts.endpoints, &self.policy, target)
            .map_err(|e| self.deny(label, target, e))
    }
}

/// `target` as a URL: a bare `host:port` (gRPC targets) becomes `tcp://host:port/`.
pub(crate) fn endpoint_url(target: &str) -> String {
    let t = target.trim();
    if t.contains("://") {
        t.to_owned()
    } else {
        format!("tcp://{t}/")
    }
}

/// Register secrets that auth added to the wire request.
fn collect_wire_secrets(p: &rigel_engine::PreparedRequest, display_url: &str, r: &mut Redactor) {
    for h in &p.headers {
        if is_sensitive_header(&h.key) {
            r.add(&h.value);
            if let Some((_, rest)) = h.value.split_once(' ') {
                r.add(rest);
            }
        }
    }
    if let (Ok(orig), Ok(now)) = (url::Url::parse(display_url), url::Url::parse(&p.url)) {
        let before: Vec<(String, String)> = orig
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        for (k, v) in now.query_pairs() {
            if !before.iter().any(|(bk, bv)| *bk == *k && *bv == *v) {
                r.add(&v);
            }
        }
    }
    if let PreparedBody::Bytes(b) = &p.body {
        // Signed/OAuth bodies may embed credentials; only the secret vars are
        // known to us, and those are already registered.
        let _ = b;
    }
}

/// Summary fields (`type` + shape/head/body) of a masked body.
fn summarize(body: &[u8], content_type: Option<&str>, inline_max: usize) -> Value {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    if body.is_empty() {
        return json!({"body": ""});
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return json!({"type": "binary", "note": "binary body; use get_response range"});
    };
    if body.len() <= inline_max {
        return json!({"body": text});
    }
    if (ct.contains("json") || text.trim_start().starts_with(['{', '[']))
        && let Ok(v) = serde_json::from_str::<Value>(text)
    {
        return json!({"type": "json", "shape": shape::json_shape(&v)});
    }
    if ct.contains("html")
        || text
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("<!doctype html")
    {
        let (title, head) = shape::html_summary(text, 300);
        return json!({"type": "html", "title": title, "text_head": head});
    }
    json!({"type": "text", "chars": text.chars().count(), "head": shape::head(text, 300)})
}

fn cap_array(items: Vec<Value>, cap: usize) -> (Vec<Value>, bool) {
    let mut used = 2;
    let mut out = vec![];
    for v in items {
        let n = v.to_string().len() + 1;
        if used + n > cap {
            return (out, true);
        }
        used += n;
        out.push(v);
    }
    (out, false)
}

fn slice_response(
    cache: &ResponseCache,
    e: &Entry,
    a: &GetResponseArgs,
    cap: usize,
) -> Result<Value, String> {
    let cached = cache
        .get(&e.r)
        .ok_or("response was evicted from the cache; run the request again")?;
    let given = [
        a.jsonpath.is_some(),
        a.range.is_some(),
        a.headers.unwrap_or(false),
        a.grep.is_some(),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if given != 1 {
        return Err("give exactly one of: jsonpath, range, headers, grep".into());
    }
    if a.headers.unwrap_or(false) {
        let hs: Vec<Value> = cached
            .meta()
            .headers
            .iter()
            .map(|(k, v)| {
                let v = if is_sensitive_header(k) {
                    "[REDACTED]".to_owned()
                } else {
                    e.redactor.mask(v).into_owned()
                };
                json!({"key": shape::head(k, 100), "value": shape::head(&v, 300)})
            })
            .collect();
        let total = hs.len();
        let (shown, truncated) = cap_array(hs, cap);
        return Ok(json!({
            "status": cached.meta().status,
            "headers": shown,
            "total_headers": total,
            "truncated": truncated,
        }));
    }
    let masked = e.redactor.mask_bytes(cached.body());
    let total = masked.len();
    if let Some(path) = &a.jsonpath {
        let v: Value =
            serde_json::from_slice(&masked).map_err(|e| format!("body is not valid JSON: {e}"))?;
        let (matches, n) = shape::jsonpath(&v, path, 10_000)?;
        let first_shape = matches.first().map(|v| shape::json_shape(v));
        let (shown, truncated) = cap_array(matches.into_iter().cloned().collect(), cap);
        let mut out = json!({
            "matches": shown,
            "total_matches": n,
            "truncated": truncated || shown.len() < n,
        });
        if shown.is_empty()
            && let Some(sh) = first_shape
        {
            out["first_match_shape"] = sh;
            out["note"] = json!("the first match exceeds the size cap; select a narrower path");
        }
        return Ok(out);
    }
    if let Some(range) = &a.range {
        let (start, end) = parse_range(range, total)?;
        let end = end.min(start.saturating_add(cap));
        let text = String::from_utf8_lossy(&masked[start..end]).into_owned();
        return Ok(json!({"range": [start, end], "total_size": total, "text": text}));
    }
    if let Some(pat) = &a.grep {
        let re = RegexBuilder::new(pat)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| format!("bad regex: {e}"))?;
        let text = String::from_utf8_lossy(&masked);
        let mut hits = vec![];
        let mut total_hits = 0;
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                total_hits += 1;
                hits.push(json!({"line": i + 1, "text": shape::head(line, 300)}));
            }
        }
        let (shown, truncated) = cap_array(hits.into_iter().take(50).collect(), cap);
        return Ok(json!({
            "matches": shown,
            "total_matching_lines": total_hits,
            "truncated": truncated || total_hits > shown.len(),
        }));
    }
    Err("unreachable".into())
}

fn parse_range(s: &str, total: usize) -> Result<(usize, usize), String> {
    let bad = || format!("bad range {s:?}; use START-END or START+LENGTH");
    let (start, end) = if let Some((a, b)) = s.split_once('+') {
        let a: usize = a.trim().parse().map_err(|_| bad())?;
        let b: usize = b.trim().parse().map_err(|_| bad())?;
        (a, a.saturating_add(b))
    } else if let Some((a, b)) = s.split_once('-') {
        let a: usize = a.trim().parse().map_err(|_| bad())?;
        let b: usize = b.trim().parse().map_err(|_| bad())?;
        (a, b.saturating_add(1))
    } else {
        return Err(bad());
    };
    if end <= start {
        return Err(format!("range {s:?} ends before its start"));
    }
    if start >= total {
        return Err(format!(
            "range starts at {start} but the body has {total} bytes"
        ));
    }
    Ok((start, end.min(total)))
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for RigelMcp {
    fn get_info(&self) -> ServerConfig {
        let server_info = Implementation::new("rigel", env!("CARGO_PKG_VERSION"))
            .with_title("Rigel")
            .with_description("AI-native API & cross-service testing MCP server");
        let base = "Rigel API client. If the tools say there is no Rigel project yet, call \
             create_project first. Explore: list_requests -> run_request (compact result + \
             response_id) -> get_response with a jsonpath/grep/range to fetch only the fields you \
             need. Write tests: read the resource rigel://docs/file-format (or the prompt \
             write_rigel_tests), call project_overview, then create_item or create_cross_test \
             (HTTP -> database -> Kafka/Redis steps passing values), validate, run, and \
             verify_change. The user sees and edits the files in the Rigel app. Credentials are \
             applied inside Rigel and known secret values are masked in results; refer to \
             variables as {{name}} and never write secret values. Calls are subject to the user's \
             agent policy and are logged.";
        let instructions = match self.inner.cfg.profile {
            ToolProfile::Core => format!(
                "{base} Active profile: core. For GxP/SOX validation protocols, requirements, \
                 traceability, environment/folder edits and fixture tools, ask the user to \
                 restart with `--profile validation` (or `--profile all` for every tool)."
            ),
            ToolProfile::Validation => format!(
                "{base} Active profile: validation. Validation protocols (GxP / SOX): call the \
                 tool validation_guide (also a prompt and a resource), then list_requirements, \
                 add_requirement, create_test_case, set_folder_order, set_env_var, traceability; \
                 a person reviews the files in a pull request and runs the protocol (run_protocol \
                 needs the user's approval in the chat). For connections, history and coverage \
                 tools, restart with `--profile all`."
            ),
            ToolProfile::All => format!(
                "{base} Validation protocols (GxP / SOX): call the tool validation_guide (also a \
                 prompt and a resource), then list_requirements, add_requirement, \
                 create_test_case, traceability; a person reviews the files in a pull request and \
                 runs the protocol (run_protocol needs the user's approval in the chat)."
            ),
        };
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(server_info)
        .with_instructions(instructions)
    }

    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let name = request.name.as_ref();
        if self.tool_router.has_route(name) && !self.inner.cfg.profile.allows(name) {
            let needed = ToolProfile::min_profile_for(name);
            let enable_hint = match needed {
                ToolProfile::Validation => "`--profile validation` (or `--profile all`)",
                ToolProfile::All => "`--profile all`",
                ToolProfile::Core => "`--profile core`",
            };
            let msg = format!(
                "tool `{name}` is not enabled in the `{}` MCP profile; restart the server with \
                 {enable_hint} to enable it",
                self.inner.cfg.profile.as_str(),
            );
            return Ok(CallToolResult::error(vec![ContentBlock::text(msg)]).into());
        }
        // The gate runs before any tool body.
        if self.no_project() && !NO_PROJECT_TOOLS.contains(&name) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(NO_PROJECT)]).into());
        }
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        self.tool_router.call(tcc).await
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        let supports_cache_hints = context
            .protocol_version()
            .is_some_and(|version| version >= rmcp::model::ProtocolVersion::V_2026_07_28);
        // Every tool in the active profile is listed: a client that ignores tools/list_changed
        // still sees them. Without a project the others answer with a clear error (see `call_tool`).
        let profile = self.inner.cfg.profile;
        let tools = self
            .tool_router
            .list_all()
            .into_iter()
            .filter(|t| profile.allows(t.name.as_ref()))
            .collect();
        Ok(rmcp::model::ListToolsResult {
            result_type: Some(rmcp::model::ResultType::COMPLETE),
            tools,
            meta: None,
            next_cursor: None,
            ttl_ms: supports_cache_hints.then_some(0),
            cache_scope: supports_cache_hints.then_some(rmcp::model::CacheScope::Public),
        })
    }

    async fn list_resources(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let mut items = vec![
            rmcp::model::Resource::new(authoring::GUIDE_URI, "rigel-file-format")
                .with_title("Rigel file format for AI agents")
                .with_description(
                    "Every file an agent may write in a Rigel project, with a cross-service example",
                )
                .with_mime_type("text/markdown"),
        ];
        if self.inner.cfg.profile.allows("validation_guide") {
            items.push(
                rmcp::model::Resource::new(guide::VALIDATION_URI, "rigel-validation")
                    .with_title("Validation protocols and evidence")
                    .with_description(
                        "Requirements, [validation] links, manual steps, protocol runs and the evidence folder",
                    )
                    .with_mime_type("text/markdown"),
            );
        }
        Ok(rmcp::model::ListResourcesResult::with_all_items(items))
    }

    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        let (text, uri) = match request.uri.as_str() {
            authoring::GUIDE_URI => (authoring::GUIDE, authoring::GUIDE_URI),
            guide::VALIDATION_URI => {
                if !self.inner.cfg.profile.allows("validation_guide") {
                    return Err(rmcp::ErrorData::resource_not_found(
                        format!(
                            "resource {} is not enabled in the `{}` MCP profile; restart the \
                             server with `--profile validation` (or `--profile all`) to enable it",
                            request.uri,
                            self.inner.cfg.profile.as_str()
                        ),
                        None,
                    ));
                }
                (guide::VALIDATION_DOC, guide::VALIDATION_URI)
            }
            _ => {
                return Err(rmcp::ErrorData::resource_not_found(
                    format!("unknown resource {}", request.uri),
                    None,
                ));
            }
        };
        Ok(rmcp::model::ReadResourceResult::new(vec![
            rmcp::model::ResourceContents::text(text, uri).with_mime_type("text/markdown"),
        ])
        .into())
    }

    async fn list_prompts(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListPromptsResult, rmcp::ErrorData> {
        let mut items = vec![rmcp::model::Prompt::new(
            "write_rigel_tests",
            Some("How to write Rigel test files (the full file-format guide)"),
            None,
        )];
        if self.inner.cfg.profile.allows("validation_guide") {
            items.push(rmcp::model::Prompt::new(
                "validation_guide",
                Some(
                    "How to build a validation protocol (requirements, IQ/OQ/PQ tests, manual steps) \
                     for a data platform, with a request example per platform",
                ),
                Some(vec![
                    rmcp::model::PromptArgument::new("platform")
                        .with_description("databricks, aws, snowflake, postgres or mysql")
                        .with_required(true),
                    rmcp::model::PromptArgument::new("system")
                        .with_description("Optional: what the system does, in the user's words")
                        .with_required(false),
                ]),
            ));
        }
        Ok(rmcp::model::ListPromptsResult::with_all_items(items))
    }

    async fn get_prompt(
        &self,
        request: rmcp::model::GetPromptRequestParams,
        _context: rmcp::service::RequestContext<RoleServer>,
    ) -> Result<rmcp::model::GetPromptResponse, rmcp::ErrorData> {
        if request.name == "validation_guide" {
            if !self.inner.cfg.profile.allows("validation_guide") {
                return Err(rmcp::ErrorData::invalid_params(
                    format!(
                        "prompt `validation_guide` is not enabled in the `{}` MCP profile; \
                         restart the server with `--profile validation` (or `--profile all`) to \
                         enable it",
                        self.inner.cfg.profile.as_str()
                    ),
                    None,
                ));
            }
            let arg = |k: &str| {
                request
                    .arguments
                    .as_ref()
                    .and_then(|m| m.get(k))
                    .and_then(Value::as_str)
            };
            let platform = arg("platform").ok_or_else(|| {
                rmcp::ErrorData::invalid_params(
                    format!(
                        "`platform` is required: one of {}",
                        guide::PLATFORMS.join(", ")
                    ),
                    None,
                )
            })?;
            let text = guide::validation_guide(platform, arg("system"))
                .map_err(|e| rmcp::ErrorData::invalid_params(e, None))?;
            return Ok(rmcp::model::GetPromptResult::new(vec![
                rmcp::model::PromptMessage::new_text(rmcp::model::Role::User, text),
            ])
            .with_description("Build a validation protocol for a data platform")
            .into());
        }
        if request.name != "write_rigel_tests" {
            return Err(rmcp::ErrorData::invalid_params(
                format!("unknown prompt {}", request.name),
                None,
            ));
        }
        let text = format!(
            "You write tests for a Rigel project as plain files the user reviews and runs. \
             Follow this guide exactly; use project_overview first, then create_item or \
             create_cross_test, then validate and run.\n\n{}",
            authoring::GUIDE
        );
        Ok(
            rmcp::model::GetPromptResult::new(vec![rmcp::model::PromptMessage::new_text(
                rmcp::model::Role::User,
                text,
            )])
            .with_description("Rigel file format for AI agents")
            .into(),
        )
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn every_registered_tool_is_explicitly_classified_in_one_profile() {
        let mut seen = BTreeSet::new();
        for (bucket, list) in [
            ("CORE_TOOLS", CORE_TOOLS),
            ("VALIDATION_ONLY_TOOLS", VALIDATION_ONLY_TOOLS),
            ("ALL_ONLY_TOOLS", ALL_ONLY_TOOLS),
        ] {
            for &name in list {
                assert!(
                    seen.insert(name.to_owned()),
                    "tool `{name}` appears more than once (duplicate in {bucket})"
                );
            }
        }
        let server = RigelMcp::new(McpConfig::with_defaults(vec![]));
        let registered: BTreeSet<String> = server
            .tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        let missing: Vec<_> = registered.difference(&seen).cloned().collect();
        let extra: Vec<_> = seen.difference(&registered).cloned().collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "tool profile lists out of sync with registered tools: missing={missing:?}, extra={extra:?}"
        );
    }

    #[test]
    fn tool_profile_parse_handles_valid_and_invalid_values() {
        assert_eq!(ToolProfile::parse("core"), Some(ToolProfile::Core));
        assert_eq!(
            ToolProfile::parse(" VALIDATION "),
            Some(ToolProfile::Validation)
        );
        assert_eq!(ToolProfile::parse("All"), Some(ToolProfile::All));
        assert_eq!(ToolProfile::parse(""), None);
        assert_eq!(ToolProfile::parse("unknown"), None);
    }
}

#[cfg(test)]
mod home_tests {
    use super::*;

    /// ADR 0048: with the start folder being the home folder, a new nested folder below it is
    /// created (its first part need not exist), while home itself, a symlink back to home and
    /// a symlink out of it are refused; without `in_home` home stays refused.
    #[test]
    fn create_below_home_only() {
        let d = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(d.path()).unwrap();
        let mk = |dir: &str, in_home: bool| {
            create_project_in(&home, dir, None, None, "tests", in_home, Some(&home))
        };
        assert!(mk("work/a", false).is_err());
        assert!(mk(".", true).is_err());
        let (p, _) = mk("work/a", true).unwrap();
        assert_eq!(p, home.join("work/a"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&home, home.join("back")).unwrap();
            let e = mk("back", true).unwrap_err();
            assert!(e.contains("home folder"), "{e}");
            let out = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(out.path(), home.join("out")).unwrap();
            assert!(mk("out/x", true).is_err());
            assert!(!out.path().join("x/rigel-project.toml").exists());
        }
    }
}

#[cfg(test)]
mod conn_tests {
    use super::*;

    /// An agent's `vars` fill request values but never a connection's: a connection resolves
    /// from the project's environment and secrets only.
    #[test]
    fn agent_vars_do_not_reach_connections() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rigel.toml"), "name = \"t\"\nformat = 1\n").unwrap();
        std::fs::write(dir.path().join("rigel-project.toml"), "name = \"t\"\n").unwrap();
        std::fs::create_dir_all(dir.path().join("environments")).unwrap();
        std::fs::write(
            dir.path().join("environments/dev.toml"),
            "name = \"dev\"\n\n[[variables]]\nkey = \"db_host\"\nvalue = \"db.local\"\n",
        )
        .unwrap();
        let c = rigel_model::fs::load_collection(dir.path()).unwrap();
        let agent: BTreeMap<String, String> = [
            ("db_host".to_owned(), "evil.example".to_owned()),
            ("kafka_host".to_owned(), "evil.example".to_owned()),
        ]
        .into();
        let s = build_scopes(dir.path(), &c, Some("dev"), &agent).unwrap();
        // Requests see the override ...
        assert_eq!(
            s.vars.environment.get("db_host").map(String::as_str),
            Some("evil.example")
        );
        assert!(s.env_overrides.contains_key("kafka_host"));
        // ... connections never do.
        assert!(!s.conn_overrides.contains_key("db_host"));
        assert!(!s.conn_overrides.contains_key("kafka_host"));
        assert_eq!(
            s.saved_vars.environment.get("db_host").map(String::as_str),
            Some("db.local")
        );
    }
}

#[cfg(test)]
mod insecure_tls_tests {
    use super::*;

    /// RIGEL-AUDIT-099: `connect-insecure` asks only about `forbid_insecure_tls`, which the
    /// agent policy has no rule for (the governance guard judges it). It is never judged as
    /// a method, so a confirm-everything production rule does not refuse it; the item op
    /// before it still is.
    #[test]
    fn connect_insecure_is_not_judged_as_a_method() {
        let p: crate::policy::Policy = toml::from_str("[[confirm]]\nenvs = [\"prod\"]\n").unwrap();
        let mut policy = EffectivePolicy::default();
        policy.add(p).unwrap();
        let g = McpGuard {
            policy,
            env: Some("prod".into()),
            approved: BTreeSet::new(),
            scope: Mutex::new(WriteScope::default()),
            denials: Mutex::default(),
            hosts: None,
        };
        assert!(g.check_op("connect-insecure", "wss://a.test:443/").is_ok());
        assert!(g.check_op("item:websocket", "wss://a.test:443/").is_err());
    }
}
