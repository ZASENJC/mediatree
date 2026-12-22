//! Outbound HTTP for every module and plugin. See the crate README for the rules.
#![forbid(unsafe_code)]

mod address;
mod client;
mod error;
mod image;
#[cfg(feature = "online")]
mod online;
mod policy;
mod redact;
mod replay;
mod transport;

pub use address::is_allowed_for_third_party;
pub use client::{Client, Request};
pub use error::{NetError, Proxy, Unanswered};
pub use image::{fetch_image, Image, IMAGE_TIMEOUT};
#[cfg(feature = "online")]
pub use online::Online;
pub use policy::{Hosts, Policy, Source, MAX_BODY};
pub use redact::without_credentials;
pub use replay::{replay_key, Replay};
pub use transport::{transport_from_env, Hop, Response, SendFuture, Transport};
