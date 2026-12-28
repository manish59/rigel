//! Kubernetes for Rigel (ADR 0050): kubeconfig profiles, resource listing, logs, exec and
//! port-forward, for the CLI and (later) the desktop app.
//!
//! The crate never prints. Everything a cluster or a kubeconfig sends is untrusted: names and
//! messages in the typed results are already cleaned of terminal control sequences
//! ([`sanitize`]). Kubeconfig content is kept in memory and in the secrets vault only; it never
//! appears in errors or `Debug` output.
//!
//! Permissions are enforced here, not in the front end: a [`Session`] built from a source
//! without `allow_exec` / `allow_write` refuses those calls.

mod error;
mod exec;
mod forward;
mod kubeconfig;
mod logs;
mod profile;
mod resources;
pub mod sanitize;
mod session;

pub use error::{Error, ErrorClass, Result};
pub use exec::{ExecEvent, ExecSession, ShellHandle, ShellInput, ShellResize};
pub use forward::{ForwardEvent, PortForward, PortSpec};
pub use kubeconfig::{ContextInfo, LocalProgram, Source};
pub use logs::{LogItem, LogLine, LogRequest, LogStream, MAX_LOG_SOURCES, parse_since};
pub use profile::{
    AddOptions, Prepared, ProfileInfo, ProfileStore, SourceKind, default_config_dir,
};
pub use resources::{
    ContainerDetail, DeploymentRow, EventRow, Listing, MAX_ITEMS, NamespaceRow, PodDetail, PodRow,
    Scope, ServiceRow, format_age,
};
pub use session::{ConnectOptions, Permissions, Session};
