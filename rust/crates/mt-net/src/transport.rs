use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::time::Instant;
use url::Url;

use crate::{NetError, Replay, Source};

/// One request on the wire. Redirects are the caller's business.
#[derive(Debug, Clone)]
pub struct Hop {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Bytes>,
    pub source: Source,
    /// Longest silence tolerated.
    pub timeout: Duration,
    pub deadline: Instant,
    /// The transport must stop reading once the body passes this many bytes.
    pub max_body: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl Response {
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub type SendFuture<'a> = Pin<Box<dyn Future<Output = Result<Response, NetError>> + Send + 'a>>;

/// Sends one hop. Dropping the future must abandon the request.
pub trait Transport: Send + Sync + std::fmt::Debug {
    fn send(&self, hop: Hop) -> SendFuture<'_>;
}

/// The transport for this process: the network in an `online` build, otherwise, or with
/// `MT_NET_OFFLINE=1`, the recordings under `MT_NET_REPLAY_DIR` (none when it is unset).
///
/// # Errors
///
/// When the recordings cannot be read or the client cannot be built.
pub fn transport_from_env() -> Result<Arc<dyn Transport>, NetError> {
    #[cfg(feature = "online")]
    if std::env::var_os("MT_NET_OFFLINE").is_none_or(|value| value != "1") {
        return Ok(Arc::new(crate::Online::new()?));
    }
    Ok(Arc::new(match std::env::var_os("MT_NET_REPLAY_DIR") {
        Some(directory) => Replay::load(&PathBuf::from(directory))?,
        None => Replay::default(),
    }))
}
