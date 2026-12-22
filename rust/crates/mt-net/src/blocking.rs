use tokio::runtime::Handle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{Client, NetError, Request, Response};

/// The client for code that must block, such as a wasmtime host import.
///
/// Call it from a blocking thread: `block_on` panics on a runtime worker.
#[derive(Debug, Clone)]
pub struct Blocking {
    client: Client,
    runtime: Handle,
}

impl Blocking {
    #[must_use]
    pub fn new(client: Client, runtime: Handle) -> Self {
        Self { client, runtime }
    }

    /// [`Client::fetch`], given up as soon as `cancelled` fires.
    ///
    /// # Errors
    ///
    /// As [`Client::fetch`], plus [`NetError::Cancelled`].
    pub fn fetch(
        &self,
        request: Request,
        deadline: Instant,
        cancelled: &CancellationToken,
    ) -> Result<Response, NetError> {
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                () = cancelled.cancelled() => Err(NetError::Cancelled),
                response = self.client.fetch(request, deadline) => response,
            }
        })
    }
}
