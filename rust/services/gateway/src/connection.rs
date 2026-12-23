//! What the gateway knows about one client connection: whether it is still there, who is on
//! the other end, and what it is being used for.

use std::future::Future;
use std::io::{self, ErrorKind, IoSlice};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;
use tokio::time::{sleep, Instant, Sleep};

/// Shared by requests on one accepted connection via `ConnectInfo<ConnectionClosed>`.
#[derive(Clone, Debug)]
pub struct ConnectionClosed {
    closed: watch::Receiver<bool>,
    peer: Option<IpAddr>,
    activity: Arc<Activity>,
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

    /// Somebody who is signed in uses this connection: never close it to make room.
    pub(crate) fn keep(&self) {
        self.activity.signed_in.store(true, Ordering::Relaxed);
    }

    /// A request has arrived.
    pub(crate) fn begin(&self) -> Exchange {
        self.activity.unread.store(false, Ordering::Relaxed);
        self.activity.enter(Phase::Request);
        Exchange(Arc::clone(&self.activity))
    }
}

/// What a connection is being used for, in the order in which it can be spared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
    /// The client has not finished a request head.
    Head,
    /// Kept open between two requests.
    Idle,
    /// A request is being read or answered.
    Request,
}

#[derive(Debug)]
pub(crate) struct Activity {
    phase: Mutex<(Phase, Instant)>,
    signed_in: AtomicBool,
    /// The last request was answered before its body had been read to the end.
    unread: AtomicBool,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            phase: Mutex::new((Phase::Head, Instant::now())),
            signed_in: AtomicBool::new(false),
            unread: AtomicBool::new(false),
        }
    }
}

impl Activity {
    /// The phase and when it began.
    pub(crate) fn now(&self) -> (Phase, Instant) {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn enter(&self, phase: Phase) {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner) = (phase, Instant::now());
    }

    /// `None` if the connection must stay, else its place in the order of closing.
    pub(crate) fn spare(&self) -> Option<(Phase, Instant)> {
        let now = self.now();
        let needed = now.0 == Phase::Request && self.signed_in.load(Ordering::Relaxed);
        (!needed).then_some(now)
    }
}

/// One request and its answer. The connection is idle once every holder is gone.
#[derive(Debug)]
pub(crate) struct Exchange(Arc<Activity>);

impl Exchange {
    /// The rest of the request body will not be read.
    pub(crate) fn abandon_upload(&self) {
        self.0.unread.store(true, Ordering::Relaxed);
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        self.0.enter(Phase::Idle);
    }
}

#[cfg(test)]
pub(crate) fn channel() -> (watch::Sender<bool>, ConnectionClosed) {
    let (sender, closed) = watch::channel(false);
    let connection = ConnectionClosed {
        closed,
        peer: None,
        activity: Arc::default(),
    };
    (sender, connection)
}

#[cfg(test)]
pub(crate) fn channel_from(peer: IpAddr) -> (watch::Sender<bool>, ConnectionClosed) {
    let (sender, mut connection) = channel();
    connection.peer = Some(peer);
    (sender, connection)
}

/// Passes socket IO through while publishing terminal transport errors to request handlers.
#[derive(Debug)]
pub(crate) struct TrackedIo<T> {
    inner: T,
    closed: watch::Sender<bool>,
    peer: Option<IpAddr>,
    activity: Arc<Activity>,
    lingering: Option<Linger>,
}

/// Closing a socket with unread input resets the connection, and a reset can make the client
/// lose an answer that has already arrived. So an answer in the middle of an upload is
/// followed by reading what the client still sends, for a while.
#[derive(Debug)]
struct Linger {
    quiet: Pin<Box<Sleep>>,
    end: Instant,
}

impl Linger {
    /// The client has noticed the answer when it stops sending for this long.
    const QUIET: Duration = Duration::from_secs(5);
    const LONGEST: Duration = Duration::from_secs(30);

    fn new() -> Self {
        Self {
            quiet: Box::pin(sleep(Self::QUIET)),
            end: Instant::now() + Self::LONGEST,
        }
    }

    /// Ready once nothing more is worth waiting for.
    fn poll<T: AsyncRead + Unpin>(&mut self, io: &mut T, cx: &mut Context<'_>) -> Poll<()> {
        let mut bytes = [0; 8 * 1024];
        while Instant::now() < self.end {
            let mut buffer = ReadBuf::new(&mut bytes);
            match Pin::new(&mut *io).poll_read(cx, &mut buffer) {
                Poll::Pending => return self.quiet.as_mut().poll(cx),
                Poll::Ready(Ok(())) if !buffer.filled().is_empty() => {
                    let quiet = Instant::now() + Self::QUIET;
                    self.quiet.as_mut().reset(quiet.min(self.end));
                }
                Poll::Ready(_) => break,
            }
        }
        Poll::Ready(())
    }
}

impl<T> TrackedIo<T> {
    pub(crate) fn new(inner: T, peer: Option<IpAddr>) -> Self {
        Self {
            inner,
            closed: watch::Sender::new(false),
            peer,
            activity: Arc::default(),
            lingering: None,
        }
    }

    pub(crate) fn activity(&self) -> &Arc<Activity> {
        &self.activity
    }

    pub(crate) fn connection_closed(&self) -> ConnectionClosed {
        ConnectionClosed {
            closed: self.closed.subscribe(),
            peer: self.peer,
            activity: Arc::clone(&self.activity),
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
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if buf.filled().len() > before && self.activity.now().0 == Phase::Idle {
            self.activity.enter(Phase::Head);
        }
        self.observe(result)
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> AsyncWrite for TrackedIo<T> {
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
        let this = &mut *self;
        if this.lingering.is_none() {
            let result = Pin::new(&mut this.inner).poll_shutdown(cx);
            ready!(this.observe(result))?;
            if !this.activity.unread.load(Ordering::Relaxed) {
                return Poll::Ready(Ok(()));
            }
        }
        let lingering = this.lingering.get_or_insert_with(Linger::new);
        lingering.poll(&mut this.inner, cx).map(Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::future::Future;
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
        let io = TrackedIo::new(stream, None);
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
        let mut io = TrackedIo::new(stream, None);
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
        let mut io = TrackedIo::new(stream, None);
        let closed = io.connection_closed();
        drop(peer);
        assert!(closed.closed().now_or_never().is_none());
        assert_eq!(
            io.write(b"x").await.unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(closed.closed().now_or_never().is_some());
    }

    /// How long closing takes after an upload that was not read to its end.
    async fn closing_time(unread: bool, client_sends: bool) -> u64 {
        let (stream, peer) = duplex(64);
        let mut io = TrackedIo::new(stream, None);
        io.activity.unread.store(unread, Ordering::Relaxed);
        let (_answers, mut upload) = tokio::io::split(peer);
        let sending = tokio::spawn(async move {
            while client_sends && upload.write_all(b"more").await.is_ok() {
                sleep(Duration::from_secs(1)).await;
            }
            std::future::pending::<()>().await;
        });
        let started = Instant::now();
        io.shutdown().await.unwrap();
        sending.abort();
        started.elapsed().as_secs()
    }

    #[tokio::test(start_paused = true)]
    async fn an_unread_upload_delays_closing_only_for_a_while() {
        assert_eq!(closing_time(false, true).await, 0);
        assert_eq!(closing_time(true, false).await, 5);
        assert_eq!(closing_time(true, true).await, 30);
    }
}
