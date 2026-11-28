//! Per-response budgets count uncompressed **bytes**. The probe copies at most the
//! policy's 256-byte threshold. Each blocking job takes at most one 32 KiB slice,
//! matching the gateway's UDS body read size. A slice can share one larger frame
//! already allocated by the producer. No job owns or polls the upstream body.
//!
//! There is no producer task or frame queue. Each downstream poll drives one
//! sync-flushed slice of the same gzip member (or its trailer), so output storage
//! covers one slice's compressed bytes plus flate2's bounded codec state.

use std::io::{self, Write};
use std::sync::Arc;

use axum::body::{Body, BodyDataStream};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use flate2::{write::GzEncoder, Compression};
use futures_util::{stream, StreamExt};
use tokio::runtime::Handle;
use tokio::sync::OwnedSemaphorePermit;

use crate::gateway::GzipPool;

use super::{set_gzip_headers, MIN_COMPRESS_BYTES};

const INPUT_SLICE_BYTES: usize = 32 * 1024;

struct Input {
    source: BodyDataStream,
    remaining: Bytes,
}

impl Input {
    fn new(body: Body) -> Self {
        Self {
            source: body.into_data_stream(),
            remaining: Bytes::new(),
        }
    }

    async fn probe_prefix(&mut self) -> io::Result<Bytes> {
        let mut bytes = BytesMut::with_capacity(MIN_COMPRESS_BYTES);
        while bytes.len() < MIN_COMPRESS_BYTES {
            let Some(slice) = self.next_slice(MIN_COMPRESS_BYTES - bytes.len()).await? else {
                break;
            };
            bytes.extend_from_slice(&slice);
        }
        Ok(bytes.freeze())
    }

    async fn next_slice(&mut self, limit: usize) -> io::Result<Option<Bytes>> {
        while self.remaining.is_empty() {
            tokio::task::consume_budget().await;
            let Some(bytes) = self.source.next().await else {
                return Ok(None);
            };
            self.remaining = bytes.map_err(io::Error::other)?;
        }
        Ok(Some(
            self.remaining.split_to(limit.min(self.remaining.len())),
        ))
    }
}

/// A matching conditional GET discards the body. The prefix alone selects its
/// representation metadata without constructing or admitting a codec.
pub(super) async fn reaches_threshold(body: Body) -> io::Result<bool> {
    Ok(Input::new(body).probe_prefix().await?.len() == MIN_COMPRESS_BYTES)
}

/// Probe an unknown length only when the client can accept a short identity body.
/// Otherwise gzip can start at the first slice, even for a short duplex response.
pub(crate) async fn stream_response(
    response: Response,
    declared: Option<usize>,
    pool: &GzipPool,
    probe_threshold: bool,
) -> Response {
    let (mut parts, body) = response.into_parts();
    let mut input = Input::new(body);
    let prefix = if probe_threshold && declared.is_none() {
        match input.probe_prefix().await {
            Ok(bytes) if bytes.len() < MIN_COMPRESS_BYTES => {
                return Response::from_parts(parts, Body::from(bytes));
            }
            Ok(bytes) => Some(bytes),
            Err(error) => {
                tracing::warn!(%error, "could not read the gzip negotiation prefix");
                return crate::local::json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &serde_json::json!({"detail": "Internal Server Error"}),
                );
            }
        }
    } else {
        None
    };
    // 04 §7: notify the client within one second when routing already knows the module is
    // offline. All other responses retain the usual bounded wait before headers are sent.
    let permit = if parts
        .extensions
        .get::<crate::service::OfflineModule>()
        .is_some()
    {
        pool.try_acquire()
    } else {
        pool.acquire().await
    };
    let Some(permit) = permit else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    set_gzip_headers(&mut parts.headers);
    // Record when the final encoded frame is yielded so a later poll for EOF stays
    // successful even if an idle consumer's deadline timer has already run.
    let footer = Arc::new(std::sync::atomic::AtomicBool::new(false));
    parts.extensions.insert(GzipFooter(footer.clone()));
    Response::from_parts(parts, gzip_body(input, prefix, permit, footer))
}

#[derive(Clone)]
pub(crate) struct GzipFooter(Arc<std::sync::atomic::AtomicBool>);
impl GzipFooter {
    pub(crate) fn delivered(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}

fn gzip_body(
    input: Input,
    prefix: Option<Bytes>,
    permit: OwnedSemaphorePermit,
    footer: Arc<std::sync::atomic::AtomicBool>,
) -> Body {
    let encoder = Encoder {
        writer: None,
        permit: Some(permit),
        runtime: Handle::current(),
    };
    let chunks = stream::try_unfold(Some((input, prefix, encoder)), move |state| {
        let footer = footer.clone();
        async move {
            let Some((mut input, prefix, encoder)) = state else {
                return Ok(None);
            };
            let slice = match prefix {
                Some(bytes) => Some(bytes),
                None => input.next_slice(INPUT_SLICE_BYTES).await?,
            };
            let (output, encoder) = encoder.encode(slice).await?;
            if encoder.is_none() {
                footer.store(true, std::sync::atomic::Ordering::Release);
            }
            Ok::<_, io::Error>(Some((
                output,
                encoder.map(|encoder| (input, None, encoder)),
            )))
        }
    });
    Body::from_stream(chunks)
}

struct Encoder {
    writer: Option<GzEncoder<Vec<u8>>>,
    // Moved into the blocking cleanup task when an unfinished encoder is dropped.
    permit: Option<OwnedSemaphorePermit>,
    runtime: Handle,
}

impl Encoder {
    async fn encode(mut self, slice: Option<Bytes>) -> io::Result<(Bytes, Option<Self>)> {
        let task = self.runtime.clone().spawn_blocking(move || {
            let mut writer = self
                .writer
                .take()
                .unwrap_or_else(|| GzEncoder::new(Vec::new(), Compression::default()));
            let Some(bytes) = slice else {
                return Ok((writer.finish()?.into(), None));
            };
            writer.write_all(&bytes)?;
            writer.flush()?;
            let output = std::mem::take(writer.get_mut());
            self.writer = Some(writer);
            Ok((output.into(), Some(self)))
        });
        // A dropped JoinHandle detaches its job. Cancel work still queued in the pool;
        // work that already started may finish only its single bounded slice.
        let _cancel_on_drop = CancelQueued(task.abort_handle());
        task.await.map_err(io::Error::other)?
    }
}

struct CancelQueued(tokio::task::AbortHandle);

impl Drop for CancelQueued {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // flate2's Drop finishes an unfinished member. Cancellation may run on a
        // Tokio worker, so move that last codec operation to the blocking pool too.
        if let Some(writer) = self.writer.take() {
            let permit = self.permit.take();
            self.runtime.spawn_blocking(move || {
                drop(writer);
                drop(permit);
            });
        }
    }
}
