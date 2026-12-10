//! Rigel's execution engine: variable resolution, HTTP, and the
//! collection runner. Shared by the CLI, desktop app and runner agents.

pub mod auth;
pub mod checks;
pub mod codefirst;
pub mod contract;
mod diagnose;
pub mod extract;
pub mod fixtures;
pub mod graphql;
pub mod history;
pub mod hooks;
pub mod http;
pub mod load;
pub mod matrix;
pub mod multipart;
pub mod net;
pub mod netlog;
pub mod prepared;
pub mod protocol;
pub mod report_html;
pub mod report_junit;
pub mod run_store;
pub mod runner;
pub mod scope;
pub mod script_lib;
pub mod secret_refs;
pub mod single;
pub mod soap;
pub mod spool;
pub mod steps;
pub mod template;
pub mod trends;
pub mod vars;

pub use codefirst::TestFile;
pub use hooks::{HookKind, HookResult};
pub use http::{AllowedFiles, HttpClient, HttpError, HttpResponse, PreparedBody, PreparedRequest};
pub use protocol::{ProtocolCall, ProtocolOutput, ProtocolService};
pub use runner::{
    RequestResult, ResponseFault, RunOptions, RunStats, RunSummary, Runner, Shard, shard_of,
};
pub use secret_refs::{ResolveFuture, SecretResolver, is_reference};
pub use single::{
    FullResponse, ItemStage, SCRIPTS_SKIPPED, SendOptions, SendOutcome, Trust, restricted_file_use,
    send_item_stage, send_one,
};
pub use steps::Step;
pub use vars::interpolate;
