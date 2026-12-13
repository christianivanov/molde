//! Core domain types for molde: configuration, the run model and errors (SPEC.md §4, §9).

pub mod config;
pub mod run;

pub use config::{Config, ConfigError};
pub use run::{RunError, RunId, RunLayout, RunManifest};
