//! Environments and variables: editor, diff, usages, hover, prod guard.

#![allow(dead_code)]

pub mod bulk;
pub mod color;
pub mod diff;
pub mod host;
pub mod ops;
pub mod scope;
pub mod secrets;
pub mod usage;
pub mod view;

pub use host::EnvHost;
