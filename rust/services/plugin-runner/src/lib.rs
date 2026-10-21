//! Placeholder crate root for `plugin-runner`.
//!
//! Exists only so the workspace can list this member before the owning card's
//! implementation lands.

#![forbid(unsafe_code)]

/// Marker so the crate is not empty while the owning card is in flight.
pub const CRATE_IS_PLACEHOLDER: bool = true;
