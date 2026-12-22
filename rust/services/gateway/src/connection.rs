//! Connection lifetime notifications for the gateway's TCP and Unix listeners.

use std::io::{self, ErrorKind, IoSlice};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;

/// Shared by requests on one accepted connection via `ConnectInfo<ConnectionClosed>`.
#[derive(Clone, Debug)]
pub struct ConnectionClosed {
    closed: watch::Receiver<bool>,
    peer: Option<IpAddr>,
}

impl ConnectionClosed {
    /// Resolves when the socket is dropped or reports a terminal transport error.
    pub(crate) async fn closed(&self) {
        // The IO owns the sole sender. Its drop wakes waiters even if no error was observed.
        let _ = self.closed.clone().wait_for(|closed| *closed).await;
    }

    /// The other end of the TCP connection; `None` on a Unix socket.
    pub(crate) fn peer(&self) -> Option<IpAddr> {
        self.peer
    }
}

/// The part of a listener address that identifies the caller.
pub trait PeerAddress {
    /// The IP address, when the transport has one.
    fn peer_ip(&self) -> Option<IpAddr>;
}

impl PeerAddress for SocketAddr {
    fn peer_ip(&self) -> Option<IpAddr> {
        Some(self.ip())
    }
}

impl PeerAddress for tokio::net::unix::SocketAddr {
    fn peer_ip(&self) -> Option<IpAddr> {
        None
    }
}

#[cfg(test)]
pub(crate) fn channel() -> (watch::Sender<bool>, ConnectionClosed) {
    let (sender, closed) = watch::channel(false);
    (sender, ConnectionClosed { closed, peer: None })
}

#[cfg(test)]
pub(crate) fn channel_from(peer: IpAddr) -> (watch::Sender<bool>, ConnectionClosed) {
    let (sender, mut connection) = channel();
    connection.peer = Some(peer);
    (sender, connection)
}

/// Wraps each accepted socket and preserves the inner listener's addresses and retry policy.
#[derive(Debug)]
pub struct TrackedListener<L>(pub L);

impl<L: Listener> Listener for TrackedListener<L> {
    type Addr = L::Addr;
    type Io = TrackedIo<L::Io>;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, peer) = self.0.accept().await;
        (TrackedIo::new(io), peer)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

impl<L> Connected<IncomingStream<'_, TrackedListener<L>>> for ConnectionClosed
where
    L: Listener,
    L::Addr: PeerAddress,
{
    fn connect_info(stream: IncomingStream<'_, TrackedListener<L>>) -> Self {
        Self {
            peer: stream.remote_addr().peer_ip(),
            ..stream.io().connection_closed()
        }
    }
}

/// Passes socket IO through while publishing terminal transport errors to request handlers.
#[derive(Debug)]
pub struct TrackedIo<T> {
    inner: T,
    closed: watch::Sender<bool>,
}

impl<T> TrackedIo<T> {
    fn new(inner: T) -> Self {
        Self {
            inner,
            closed: watch::Sender::new(false),
        }
    }

    fn connection_closed(&self) -> ConnectionClosed {
        ConnectionClosed {
            closed: self.closed.subscribe(),
            peer: None,
        }
    }

    fn observe<R>(&self, result: Poll<io::Result<R>>) -> Poll<io::Result<R>> {
        if let Poll::Ready(Err(error)) = &result {
            if matches!(
                error.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::NotConnected
            ) {
                self.closed.send_replace(true);
            }
        }
        result
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for TrackedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // EOF ends the read half. The peer can still receive the response.
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        self.observe(result)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TrackedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.observe(result)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.observe(result)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_flush(cx);
        self.observe(result)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_shutdown(cx);
        self.observe(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::future::Future;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::task::{Wake, Waker};
    use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};

    #[derive(Default)]
    struct WakeFlag(AtomicBool);

    impl Wake for WakeFlag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[tokio::test]
    async fn io_drop_wakes_waiter_even_after_another_wait_is_cancelled() {
        let (stream, _peer) = duplex(1);
        let io = TrackedIo::new(stream);
        let closed = io.connection_closed();
        assert!(closed.closed().now_or_never().is_none());
        let mut waiting = std::pin::pin!(closed.closed());
        let wake = Arc::new(WakeFlag::default());
        let waker = Waker::from(wake.clone());
        assert!(waiting
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        drop(io);
        assert!(wake.0.load(Ordering::Acquire));
        assert!(waiting.now_or_never().is_some());
        assert!(closed.clone().closed().now_or_never().is_some());
    }

    #[tokio::test]
    async fn read_eof_still_allows_a_vectored_reply() {
        let (stream, mut peer) = duplex(3);
        let mut io = TrackedIo::new(stream);
        let closed = io.connection_closed();
        peer.shutdown().await.unwrap();
        assert_eq!(io.read(&mut [0]).await.unwrap(), 0);
        assert!(closed.closed().now_or_never().is_none());
        assert!(io.is_write_vectored());
        let parts = [IoSlice::new(b"a"), IoSlice::new(b"bcd")];
        assert_eq!(io.write_vectored(&parts).await.unwrap(), 3);
        io.flush().await.unwrap();
        io.shutdown().await.unwrap();
        let mut reply = Vec::new();
        peer.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply, b"abc");
        assert!(closed.closed().now_or_never().is_none());
    }

    #[tokio::test]
    async fn broken_write_signals_while_io_is_still_alive() {
        let (stream, peer) = duplex(1);
        let mut io = TrackedIo::new(stream);
        let closed = io.connection_closed();
        drop(peer);
        assert!(closed.closed().now_or_never().is_none());
        assert_eq!(
            io.write(b"x").await.unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(closed.closed().now_or_never().is_some());
    }
}
