//! Rigel private runner: registers with a team server with a one-time token, pulls jobs
//! (long poll), runs them with `rigel-engine` under policy, streams logs and uploads
//! reports. See `docs/server.md` ("Runners").

pub mod agent;
pub mod client;
pub mod exec;
pub mod identity;
pub mod remote;
pub mod report;

pub use agent::{Agent, AgentConfig, Poll};
pub use exec::ExecConfig;
