//! Hosts one `mediatree:scraper@1` component. See the crate README.
#![forbid(unsafe_code)]

mod bindings;
mod budget;
mod cache;
mod engine;
mod error;
mod host;
mod installed;
mod json;
mod limits;
mod log;
mod manifest;
mod runner;
mod single_flight;
pub mod wire;

pub use cache::{Clock, SystemClock};
pub use error::PluginError;
pub use installed::{refuse, Installed};
pub use log::one_line;
pub use manifest::{Manifest, ManifestError};
pub use mt_net::Source;
pub use runner::{Description, Operation, PluginRunner, ResolveInput, ResolveMode};
pub use runner::{RunnerConfig, ScrapeContext, TIMEOUT_KEY};

/// The interface version this crate hosts.
pub const WIT_PACKAGE: &str = "mediatree:scraper@1.0.0";
/// The world a plugin must implement.
pub const WIT_WORLD: &str = "scraper-plugin";
