//! Accept connections and decide which of them may stay.
//!
//! `axum::serve` waits for a request without any limit, so a few hundred clients that send
//! half a request head would use up every file descriptor. Here a head has to arrive in
//! time, an upload has to keep moving, and when no more connections fit, one that nobody is
//! waiting for makes room. Everything else may take as long as it likes: a paused video,
//! the event stream, a browser that keeps its connection for later.

use std::collections::HashMap;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::Router;
use bytes::Bytes;
use hyper::body::{Body as HttpBody, Frame, Incoming, SizeHint};
use hyper::server::conn::http1;
use hyper::service::{service_fn, Service};
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::watch;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};
use tokio::time::{interval, sleep, Instant, MissedTickBehavior, Sleep};

use crate::connection::{Activity, Exchange, Phase, TrackedIo};

/// How many connections to close at once when the process has no file descriptor left.
/// The modules' connections need some as well.
const ROOM: usize = 16;

/// How long a request head may still take once the gateway is stopping.
const HEAD_WHILE_STOPPING: Duration = Duration::from_secs(1);

/// What a connection may use.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Open connections.
    pub connections: usize,
    /// From the first byte, or from the start of the connection, to the end of the head.
    pub head: Duration,
    /// Between two pieces of a request body. The whole upload has no limit.
    pub upload_pause: Duration,
}

impl Limits {
    /// Limits that leave this process enough file descriptors to work. A request can need
    /// two: the client's connection and the module's.
    pub fn for_process() -> Self {
        let files = rustix::process::getrlimit(rustix::process::Resource::Nofile).current;
        let files = files.map_or(usize::MAX, |files| files.try_into().unwrap_or(usize::MAX));
        Self {
            connections: (files.saturating_sub(64) / 2).clamp(16, 1024),
            head: Duration::from_secs(30),
            upload_pause: Duration::from_secs(60),
        }
    }
}

/// A socket that takes connections.
pub trait Accept: Send + 'static {
    /// One accepted connection.
    type Io: AsyncRead + AsyncWrite + Unpin + Send + 'static;
    /// The next connection and the address of its other end, if the transport has one.
    fn next(&self) -> impl Future<Output = io::Result<(Self::Io, Option<IpAddr>)>> + Send;
}

impl Accept for TcpListener {
    type Io = tokio::net::TcpStream;
    async fn next(&self) -> io::Result<(Self::Io, Option<IpAddr>)> {
        let (io, peer) = self.accept().await?;
        Ok((io, Some(peer.ip())))
    }
}

impl Accept for UnixListener {
    type Io = tokio::net::UnixStream;
    async fn next(&self) -> io::Result<(Self::Io, Option<IpAddr>)> {
        Ok((self.accept().await?.0, None))
    }
}

/// Serve until `stop` becomes true, then finish the requests in progress.
pub async fn serve<L: Accept>(
    listener: L,
    router: Router,
    limits: Limits,
    mut stop: watch::Receiver<bool>,
) {
    let mut open = Open::default();
    let mut tick = interval(Duration::from_secs(1).min(limits.head));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let accepted = tokio::select! {
            () = stopped(&mut stop) => break,
            Some(ended) = open.tasks.join_next_with_id() => {
                open.forget(&ended);
                continue;
            }
            _ = tick.tick() => {
                open.close_unfinished_heads(limits.head);
                continue;
            }
            accepted = listener.next() => accepted,
        };
        match accepted {
            Ok((io, peer)) => {
                if open.connections.len() >= limits.connections && open.make_room(1) == 0 {
                    open.warn("every connection is in use, refusing a new one");
                    continue;
                }
                let io = TrackedIo::new(io, peer);
                let activity = Arc::clone(io.activity());
                let task = connection(io, router.clone(), limits.upload_pause, stop.clone());
                open.add(activity, task);
            }
            Err(error) if ended_before_accept(&error) => {}
            Err(error) => {
                open.warn(&format!("cannot accept a connection: {error}"));
                if open.make_room(ROOM) == 0 {
                    sleep(Duration::from_millis(100)).await;
                } else if let Some(ended) = open.tasks.join_next_with_id().await {
                    open.forget(&ended);
                }
            }
        }
    }
    drop(listener);
    while !open.connections.is_empty() {
        tokio::select! {
            Some(ended) = open.tasks.join_next_with_id() => open.forget(&ended),
            _ = tick.tick() => open.close_unfinished_heads(HEAD_WHILE_STOPPING),
        }
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    // A lost sender means that the process is ending.
    let _ = stop.wait_for(|stop| *stop).await;
}

/// The client was gone before it was accepted. That says nothing about the listener.
fn ended_before_accept(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::ConnectionRefused | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
    )
}

#[derive(Default)]
struct Open {
    tasks: JoinSet<()>,
    /// Without the connections that have been told to close.
    connections: HashMap<Id, (Arc<Activity>, AbortHandle)>,
    warned: Option<Instant>,
}

impl Open {
    fn add(&mut self, activity: Arc<Activity>, task: impl Future<Output = ()> + Send + 'static) {
        let task = self.tasks.spawn(task);
        self.connections.insert(task.id(), (activity, task));
    }

    fn forget(&mut self, ended: &Result<(Id, ()), JoinError>) {
        let id = ended.as_ref().map_or_else(JoinError::id, |(id, ())| *id);
        self.connections.remove(&id);
    }

    fn close_unfinished_heads(&mut self, limit: Duration) {
        self.connections.retain(|_, (activity, task)| {
            let (phase, since) = activity.now();
            let keep = phase != Phase::Head || since.elapsed() < limit;
            if !keep {
                task.abort();
            }
            keep
        });
    }

    /// Close up to `count` connections, those that matter least first. Returns how many.
    fn make_room(&mut self, count: usize) -> usize {
        let mut spare: Vec<_> = self
            .connections
            .iter()
            .filter_map(|(id, (activity, _))| Some((activity.spare()?, *id)))
            .collect();
        spare.sort_unstable_by_key(|(rank, _)| *rank);
        spare.truncate(count);
        for (_, id) in &spare {
            if let Some((_, task)) = self.connections.remove(id) {
                task.abort();
            }
        }
        spare.len()
    }

    /// At most once a minute: this happens under load.
    fn warn(&mut self, message: &str) {
        let recently = |at: Instant| at.elapsed() < Duration::from_secs(60);
        if !self.warned.is_some_and(recently) {
            self.warned = Some(Instant::now());
            tracing::warn!(open = self.connections.len(), "{message}");
        }
    }
}

async fn connection<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    io: TrackedIo<T>,
    router: Router,
    upload_pause: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let client = io.connection_closed();
    let router = TowerToHyperService::new(router);
    let service = service_fn(move |request: Request<Incoming>| {
        let exchange = Arc::new(client.begin());
        let (mut parts, body) = request.into_parts();
        parts.extensions.insert(ConnectInfo(client.clone()));
        let body = Body::new(Upload {
            body,
            exchange: Arc::clone(&exchange),
            pause: upload_pause,
            waiting: None,
            ended: false,
        });
        let answer = router.call(Request::from_parts(parts, body));
        async move {
            let answer: Response<Body> = answer.await?;
            Ok::<_, std::convert::Infallible>(answer.map(|body| Download {
                body,
                _exchange: exchange,
            }))
        }
    });
    let mut serving =
        std::pin::pin!(http1::Builder::new().serve_connection(TokioIo::new(io), service));
    let ended = tokio::select! {
        ended = serving.as_mut() => ended,
        () = stopped(&mut stop) => {
            serving.as_mut().graceful_shutdown();
            serving.await
        }
    };
    if let Err(error) = ended {
        tracing::debug!(%error, "a connection ended early");
    }
}

/// A request body that gives up on a client which stops sending. The clock only runs while
/// somebody waits for more, so a slow module is not held against the client.
struct Upload {
    body: Incoming,
    exchange: Arc<Exchange>,
    pause: Duration,
    waiting: Option<Pin<Box<Sleep>>>,
    ended: bool,
}

impl Drop for Upload {
    fn drop(&mut self) {
        if !self.ended && !self.body.is_end_stream() {
            self.exchange.abandon_upload();
        }
    }
}

impl HttpBody for Upload {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        if let Poll::Ready(frame) = Pin::new(&mut self.body).poll_frame(cx) {
            self.waiting = None;
            self.ended = frame.is_none();
            return Poll::Ready(frame.map(|frame| frame.map_err(io::Error::other)));
        }
        let pause = self.pause;
        let waiting = self.waiting.get_or_insert_with(|| Box::pin(sleep(pause)));
        ready!(waiting.as_mut().poll(cx));
        Poll::Ready(Some(Err(ErrorKind::TimedOut.into())))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// A response body that keeps its connection busy until it has been sent.
struct Download {
    body: Body,
    _exchange: Arc<Exchange>,
}

impl HttpBody for Download {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests;
