//! De-frame the upstream body's bytes as they arrive. One bounded socket buffer and one
//! downstream slot per request; neither allocation depends on the advertised chunk size.
use std::future::Future;
use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use bytes::Bytes;
use futures_util::Stream;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::net::unix::OwnedReadHalf;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{until, upload, MAX_HEADER_BYTES};

pub(super) const READ_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) enum Framing {
    Length(u64),
    UntilClose,
    ChunkSize,
    ChunkData(u64),
    ChunkEnd,
    Done,
}

fn invalid(detail: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, detail)
}
fn truncated() -> io::Error {
    io::Error::new(ErrorKind::UnexpectedEof, "incomplete HTTP body")
}

/// Read one CRLF-terminated metadata line, including the delimiter in the byte budget.
/// `take` caps reads even when the peer closes partway through a line.
pub(super) async fn line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    budget: usize,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(budget as u64)
        .read_until(b'\n', &mut bytes)
        .await?;
    if !bytes.ends_with(b"\r\n") {
        return Err(if bytes.len() == budget {
            invalid("HTTP metadata exceeds budget")
        } else {
            truncated()
        });
    }
    bytes.truncate(bytes.len() - 2);
    Ok(bytes)
}

pub(super) struct Decoder<R> {
    reader: BufReader<R>,
    framing: Framing,
}
impl<R: AsyncRead + Unpin> Decoder<R> {
    pub(super) fn new(reader: BufReader<R>, framing: Framing) -> Self {
        Self { reader, framing }
    }

    async fn bytes(&mut self, remaining: u64) -> io::Result<Bytes> {
        let buf = self.reader.fill_buf().await?;
        let size = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len())
            .min(READ_BYTES);
        let data = Bytes::copy_from_slice(&buf[..size]);
        self.reader.consume(size);
        Ok(data)
    }

    async fn begin_chunk(&mut self) -> io::Result<Framing> {
        let size_line = line(&mut self.reader, MAX_HEADER_BYTES).await?;
        let hex = size_line
            .split(|b| *b == b';')
            .next()
            .unwrap_or_default()
            .trim_ascii_end();
        if hex.is_empty() || !hex.iter().all(u8::is_ascii_hexdigit) {
            return Err(invalid("invalid HTTP chunk size"));
        }
        let size = std::str::from_utf8(hex)
            .ok()
            .and_then(|v| u64::from_str_radix(v, 16).ok())
            .ok_or_else(|| invalid("invalid HTTP chunk size"))?;
        if size != 0 {
            return Ok(Framing::ChunkData(size));
        }
        // Consume the complete trailer section before declaring a clean end. The downstream
        // hop receives the decoded payload and does not advertise upstream trailers.
        let mut budget = MAX_HEADER_BYTES;
        loop {
            let trailer = line(&mut self.reader, budget).await?;
            if trailer.is_empty() {
                return Ok(Framing::Done);
            }
            budget -= trailer.len() + 2;
        }
    }

    async fn deliver(&mut self, tx: &mpsc::Sender<Bytes>) -> io::Result<()> {
        while !self.finished() {
            let Ok(slot) = tx.reserve().await else {
                return Err(io::Error::new(ErrorKind::BrokenPipe, "downstream closed"));
            };
            let Some(data) = self.next_piece().await? else {
                break;
            };
            slot.send(data);
        }
        Ok(())
    }

    fn finished(&self) -> bool {
        matches!(self.framing, Framing::Length(0) | Framing::Done)
    }

    pub(super) async fn next_piece(&mut self) -> io::Result<Option<Bytes>> {
        loop {
            match self.framing {
                Framing::Done | Framing::Length(0) => return Ok(None),
                Framing::ChunkSize => self.framing = self.begin_chunk().await?,
                Framing::ChunkEnd => {
                    if !line(&mut self.reader, 2).await?.is_empty() {
                        return Err(invalid("missing chunk terminator"));
                    }
                    self.framing = Framing::ChunkSize;
                }
                Framing::UntilClose => {
                    let data = self.bytes(u64::MAX).await?;
                    return Ok((!data.is_empty()).then_some(data));
                }
                Framing::Length(remaining) | Framing::ChunkData(remaining) => {
                    let data = self.bytes(remaining).await?;
                    if data.is_empty() {
                        return Err(truncated());
                    }
                    let rest = remaining - data.len() as u64;
                    self.framing = match self.framing {
                        Framing::Length(_) => Framing::Length(rest),
                        _ if rest == 0 => Framing::ChunkEnd,
                        _ => Framing::ChunkData(rest),
                    };
                    return Ok(Some(data));
                }
            }
        }
    }
}

impl Decoder<OwnedReadHalf> {
    async fn relay(
        mut self,
        tx: mpsc::Sender<Bytes>,
        pending: Option<upload::Pending>,
        deadline: Option<Instant>,
    ) -> io::Result<()> {
        let Some(mut upload) = pending else {
            return self.deliver(&tx).await;
        };
        // Keep the same read future alive when upload finishes: it can own partial framing.
        {
            let deliver = self.deliver(&tx);
            tokio::pin!(deliver);
            tokio::select! { biased;
                sent = &mut upload => { sent?; return deliver.await; },
                result = &mut deliver => result?,
            }
        }
        // Complete response: the HTTP client can now receive a normal EOF. Only the
        // still-open request direction continues, until framing completion or real cancellation.
        upload::continue_after_response(upload, self.reader, deadline);
        Ok(())
    }
}

/// Dropping an incomplete response cancels its socket owner. At complete response EOF
/// the independent upload, if any, retains the input/connection and the original deadline.
#[derive(Debug)]
pub struct BodyStream {
    frames: mpsc::Receiver<Bytes>,
    worker: Option<JoinHandle<io::Result<()>>>,
    finished: bool,
    deadline: Option<Instant>,
    duplex: bool,
}
impl BodyStream {
    pub(super) fn start(
        decoder: Decoder<OwnedReadHalf>,
        pending: Option<upload::Pending>,
        deadline: Option<Instant>,
    ) -> Self {
        let (tx, frames) = mpsc::channel(1);
        let duplex = pending.is_some();
        // The server may never poll a bodyless response. Transfer the live input owner
        // here, before returning the response head to the HTTP driver.
        let worker = if decoder.finished() {
            if let Some(upload) = pending {
                upload::continue_after_response(upload, decoder.reader, deadline);
            }
            drop(tx);
            None
        } else {
            Some(tokio::spawn(async move {
                until(deadline, decoder.relay(tx, pending, deadline))
                    .await
                    .map_err(|_| io::Error::new(ErrorKind::TimedOut, "route deadline elapsed"))?
            }))
        };
        Self {
            frames,
            worker,
            finished: false,
            deadline,
            duplex,
        }
    }

    pub(crate) fn has_pending_upload(&self) -> bool {
        self.duplex
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Convert to the outgoing axum body while preserving per-frame errors.
    pub fn into_body(self) -> Body {
        Body::from_stream(self)
    }
}
impl Drop for BodyStream {
    fn drop(&mut self) {
        if let Some(worker) = &self.worker {
            worker.abort();
        }
    }
}
impl Stream for BodyStream {
    type Item = io::Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.finished {
            return Poll::Ready(None);
        }
        // A caller may poll for EOF long after receiving the final byte. A completed
        // worker's terminal status remains stable; only a still-pending data frame expires.
        match self.frames.poll_recv(cx) {
            Poll::Ready(None) => (),
            available => {
                if self.deadline.is_some_and(|end| Instant::now() >= end) {
                    self.finished = true;
                    if let Some(worker) = &self.worker {
                        worker.abort();
                    }
                    self.frames.close();
                    return Poll::Ready(Some(Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "route deadline elapsed",
                    ))));
                }
                return available.map(|item| item.map(Ok));
            }
        }
        let Some(worker) = self.worker.as_mut() else {
            return Poll::Ready(None);
        };
        let result = std::task::ready!(Pin::new(worker).poll(cx));
        self.finished = true;
        Poll::Ready(
            result
                .unwrap_or_else(|_| Err(io::Error::other("upstream reader stopped")))
                .err()
                .map(Err),
        )
    }
}
