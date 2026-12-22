//! Walks media libraries and keeps the database rows in step with the files.

#![forbid(unsafe_code)]

mod cleanup;
mod item;
mod jobs;
mod log;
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
