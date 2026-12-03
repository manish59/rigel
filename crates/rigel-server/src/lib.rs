//! Rigel team server: orgs, teams, workspaces, RBAC, sessions and API tokens,
//! OIDC single sign-on and a hash-chained audit log, on axum + Postgres.

pub mod app;
pub mod audit;
pub mod auth;
pub mod config;
pub mod crypto;
pub mod dns;
pub mod error;
pub mod identity;
pub mod jobs;
pub mod oidc;
pub mod openapi;
pub mod orgs;
pub mod providers;
pub mod ratelimit;
pub mod rbac;

pub use app::{AppState, Shared, build_state, build_state_with, router, serve};
pub use config::Config;
