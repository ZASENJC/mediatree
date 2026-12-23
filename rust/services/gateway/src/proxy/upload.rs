//! Generate request framing for the gateway-to-module hop. The incoming Body already
//! contains decoded frames. A known length stays fixed; an unknown length is chunked.
use crate::connection::ConnectionClosed;
use std::{future::Future, io};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use axum::body::{Body, HttpBody};
use futures_util::future::BoxFuture;
use http_body_util::BodyExt;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

pub(super) type Pending = BoxFuture<'static, io::Result<()>>;

/// The request direction of a module connection.
struct Input {
    writer: Option<OwnedWriteHalf>,
    /// The module has the whole request, whether or not the upload future saw its end.
    complete: bool,
}

/// Shutting this direction down tells the module that the rest of an upload will not come.
/// After a complete request that must not happen: a server takes an end of input during its
/// response for a client that left, and cuts the response off.
impl Drop for Input {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take().filter(|_| self.complete) {
            writer.forget();
        }
    }
}

pub(super) fn send(
    writer: OwnedWriteHalf,
    body: Body,
    length: Option<u64>,
    connection: Option<ConnectionClosed>,
) -> Pending {
    let mut input = Input {
        writer: Some(writer),
        complete: length == Some(0),
    };
    Box::pin(async move {
        let input = &mut input;
        let Some(writer) = &mut input.writer else {
            return Ok(());
        };
        let upload = write(writer, body, length, &mut input.complete);
        match while_connected(upload, connection).await {
            Err(e) if peer_closed(&e) => Ok(()),
            other => other,
        }
    })
}

/// Connection disposal also cancels a pending write, where the upload cannot poll
/// its request body for an error. A finished response never fires this signal.
async fn while_connected<F: Future<Output = io::Result<()>>>(
    work: F,
    connection: Option<ConnectionClosed>,
) -> io::Result<()> {
    let Some(connection) = connection else {
        return work.await;
    };
    tokio::select! { biased;
        result = work => result,
        () = connection.closed() => Err(interrupted()),
    }
}

/// The client, not the module, ended the upload.
fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "upload interrupted")
}

/// Once all upstream response bytes have been received, their downstream owner may
/// disappear immediately (HEAD/204, Content-Length, or normal end of stream). The
/// input still owns its original HTTP body, UDS write half and absolute route deadline.
/// Dropping an unfinished input on a short pause would silently truncate valid uploads.
pub(super) fn continue_after_response(
    upload: Pending,
    mut reader: BufReader<OwnedReadHalf>,
    deadline: Option<tokio::time::Instant>,
) {
    tokio::spawn(async move {
        let finish = async {
            tokio::select! { biased;
                sent = upload => sent,
                ended = peer_finished(&mut reader) => ended,
            }
        };
        match super::until(deadline, finish).await {
            Ok(Ok(())) => (),
            Ok(Err(_)) => tracing::debug!("post-response upload interrupted"),
            Err(_) => tracing::debug!("post-response upload reached route deadline"),
        }
    });
}

/// EOF can also mean a write-side-only shutdown: the application can still receive.
/// A failed zero-byte write confirms closure without adding bytes to the HTTP upload.
/// After an ambiguous half-close, recheck for a later *actual* close. No number of
/// inconclusive probes decides upload completion; progress and cancellation run concurrently.
async fn peer_finished(reader: &mut BufReader<OwnedReadHalf>) -> io::Result<()> {
    match reader.fill_buf().await {
        Ok([]) => (),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "extra bytes after final response",
            ))
        }
        Err(e) if peer_closed(&e) => return Ok(()),
        Err(e) => return Err(e),
    }
    loop {
        match reader.get_ref().as_ref().try_write(&[]) {
            Err(e) if peer_closed(&e) => return Ok(()),
            Ok(_) => (),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return Err(e),
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// The peer can close its request direction after selecting a final response.
fn peer_closed(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::NotConnected
    )
}

use super::{ProxyError, UpstreamRequest};

pub(super) fn prepare<V: AsRef<[u8]> + Clone + From<String>>(
    request: &UpstreamRequest<V>,
    body: &Body,
) -> Result<(Vec<u8>, Option<u64>), ProxyError> {
    let mut request = request.clone();
    let declared = super::content_length(&request.headers)?;
    let exact = body.size_hint().exact();
    if matches!((declared, exact), (Some(a), Some(b)) if a != b) {
        return Err(ProxyError::Request(io::Error::new(
            io::ErrorKind::InvalidData,
            "upload length mismatch",
        )));
    }
    let length = declared.or(exact);
    request.headers.retain(|(k, _)| {
        !["content-length", "transfer-encoding", "trailer"]
            .iter()
            .any(|h| k.eq_ignore_ascii_case(h))
    });
    if request.header("host").is_none() {
        request
            .headers
            .push(("host".into(), "localhost".to_string().into()));
    }
    match length {
        Some(n) => request
            .headers
            .push(("content-length".into(), n.to_string().into())),
        None => request
            .headers
            .push(("transfer-encoding".into(), "chunked".to_string().into())),
    }
    Ok((request.wire_head()?, length))
}

async fn write<W: AsyncWrite + Unpin>(
    out: &mut W,
    mut body: Body,
    mut left: Option<u64>,
    complete: &mut bool,
) -> io::Result<()> {
    while let Some(frame) = body.frame().await {
        tokio::task::consume_budget().await;
        let frame = frame.map_err(|_| interrupted())?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        if let Some(remaining) = left.as_mut() {
            *remaining = remaining.checked_sub(data.len() as u64).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "upload exceeds Content-Length")
            })?;
            out.write_all(&data).await?;
            *complete = *remaining == 0;
        } else {
            out.write_all(format!("{:x}\r\n", data.len()).as_bytes())
                .await?;
            out.write_all(&data).await?;
            out.write_all(b"\r\n").await?;
        }
    }
    match left {
        None => {
            out.write_all(b"0\r\n\r\n").await?;
            *complete = true;
        }
        Some(0) => (),
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete upload",
            ))
        }
    }
    out.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn actual_downstream_disposal_cancels_an_upload_waiting_on_a_small_writer() {
        let (sender, closed) = crate::connection::channel();
        let (mut small_writer, mut module) = tokio::io::duplex(1);
        let body = Body::from("abcd");
        let task = tokio::spawn(async move {
            let mut complete = false;
            let upload = write(&mut small_writer, body, Some(4), &mut complete);
            while_connected(upload, Some(closed)).await
        });
        // The module has received one byte. At most one more fits; completion now
        // requires the consumer, so this confirms the outstanding write without load.
        assert_eq!(module.read_u8().await.unwrap(), b'a');
        assert!(!task.is_finished());
        drop(sender); // the HTTP connection driver disposed of the I/O owner
        let ended = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ended.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        let mut remaining = Vec::new();
        module.read_to_end(&mut remaining).await.unwrap();
        assert!(remaining.len() <= 1);
    }
}
