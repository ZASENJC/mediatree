//! Walks media libraries and keeps the database rows in step with the files.

#![forbid(unsafe_code)]

mod cleanup;
mod identity;
mod item;
mod jobs;
mod log;
mod offline;
mod record;
mod renames;
mod run;
mod service;
mod startup;
mod status;
mod store;
#[cfg(test)]
mod tests;
mod time;
mod walk;

pub use service::Scan;
