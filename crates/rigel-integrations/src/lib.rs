//! End-to-end test integrations behind `pm.storage`, `pm.logs`, `pm.traces` and `pm.browser`.
//!
//! * [`storage`]: S3-compatible object stores (AWS S3, MinIO, R2, GCS interop), signed with the
//!   engine's SigV4 code.
//! * [`observability`]: logs (Loki, Elasticsearch/OpenSearch) and traces (Jaeger, Tempo).
//! * [`cdp`] and [`browser`]: a real Chrome/Chromium/Edge driven over the DevTools Protocol.
//!
//! [`Integrations`] is the [`rigel_script::IntegrationService`] the CLI (and any embedder) hands
//! to the runner. Connections live in the collection (`storage/`, `observability/`,
//! `browser.toml`); secrets are named, never written in files.

pub mod browser;
pub mod cdp;
pub mod config;
pub mod correlate;
pub mod hub;
pub mod objects;
pub mod observability;
pub mod preview;
pub mod storage;

pub use hub::{Integrations, Settings};
