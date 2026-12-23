//! Walks media libraries and keeps the database rows in step with the files.

#![forbid(unsafe_code)]

mod cleanup;
mod identity;
mod item;
mod jobs;
mod known;
mod listing;
mod log;
mod losses;
mod offline;
mod pairing;
mod record;
mod run;
mod service;
mod startup;
mod status;
mod store;
#[cfg(test)]
mod tests;
mod time;
mod volumes;
mod walk;

pub use service::Scan;
