//! Cloud-hosted configuration data for Codex.
//!
//! This crate owns transport, caching, and refresh behavior for cloud-delivered
//! config data. Parsing and composition remain in `codex-config`.

mod backend;
mod bundle_loader;
mod cache;
mod chatgpt;
mod config_source;
mod metrics;
mod service;
mod startup;
mod validation;

pub use bundle_loader::chatgpt_config_bundle_loader;
pub use bundle_loader::chatgpt_config_bundle_loader_for_storage_without_cache;
pub use bundle_loader::managed_config_bundle_loader;
pub use bundle_loader::managed_config_bundle_loader_for_auth;
pub use bundle_loader::managed_config_bundle_loader_for_storage;
pub use bundle_loader::managed_config_bundle_loader_for_storage as chatgpt_config_bundle_loader_for_storage;

pub use startup::bind_bootstrap_auth;
