use super::*;
use crate::connection::ConnectionClosed;
use axum::routing::{get, post};
use futures_util::StreamExt;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const HALF: &[u8] = b"GET /quick HTTP/1.1\r\nhost: x\r\nx-a: ";
const QUICK: &[u8] = b"GET /quick HTTP/1.1\r\nhost: x\r\n\r\n";

fn limits(connections: usize) -> Limits {
    Limits {
        connections,
        head: Duration::from_millis(500),
        upload_pause: Duration::from_secs(1),
    }
}

/// `/quick` answers at once. `/film` and `/public` send one piece and then pause for good,
/// the first for somebody who is signed in. `/upload` reports how the request body ended.
fn router() -> Router {
    let endless = || {
        let piece = futures_util::stream::iter([Ok::<_, io::Error>("piece")]);
        Body::from_stream(piece.chain(futures_util::stream::pending()))
    };
    let film = move |ConnectInfo(client): ConnectInfo<ConnectionClosed>| async move {
        client.keep();
        endless()
    };
    let upload = |body: Body| async {
        match axum::body::to_bytes(body, usize::MAX).await {
            Ok(body) => format!("got {}", body.len()),
            Err(_) => "gave up".to_owned(),
        }
    };
    Router::new()
        .route("/quick", get(|| async { "quick" }))
        .route("/film", get(film))
        .route("/public", get(move || async move { endless() }))
        .route("/upload", post(upload))
}

struct Server {
    address: SocketAddr,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

async fn start(limits: Limits) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = watch::Sender::new(false);
    let task = tokio::spawn(serve(listener, router(), limits, stop.subscribe()));
    Server {
        address,
        stop,
        task,
    }
}

impl Server {
    async fn send(&self, bytes: &[u8]) -> TcpStream {
        let mut client = TcpStream::connect(self.address).await.unwrap();
        client.write_all(bytes).await.unwrap();
        client
    }

    async fn open(&self, path: &str) -> TcpStream {
        let request = format!("GET {path} HTTP/1.1\r\nhost: x\r\n\r\n");
        let mut client = self.send(request.as_bytes()).await;
        assert!(answer(&mut client).await.contains("200 OK"), "{path}");
        client
    }
}

async fn answer(client: &mut TcpStream) -> String {
    let mut bytes = [0; 1024];
    let read = timeout(Duration::from_secs(5), client.read(&mut bytes)).await;
    let read = read.expect("an answer in time").unwrap_or(0);
    String::from_utf8_lossy(&bytes[..read]).into_owned()
}

/// Whether the server closes this connection within `limit`.
async fn closed(client: &mut TcpStream, limit: Duration) -> bool {
    let mut byte = [0; 256];
    timeout(limit, async {
        while !matches!(client.read(&mut byte).await, Ok(0) | Err(_)) {}
    })
    .await
    .is_ok()
}

const SOON: Duration = Duration::from_secs(5);
const BRIEFLY: Duration = Duration::from_millis(50);

/// DIFF-124
#[tokio::test]
async fn only_an_unfinished_request_head_runs_out_of_time() {
    let server = start(limits(100)).await;
    let mut film = server.open("/film").await;
    let mut idle = server.open("/quick").await;
    let mut silent = server.send(b"").await;
    let mut half = server.send(HALF).await;
    let mut second_half = server.open("/quick").await;
    second_half.write_all(HALF).await.unwrap();
    // Another byte now and then does not buy more time.
    let (mut slow_read, mut slow_write) = server.send(HALF).await.into_split();
    let trickle = tokio::spawn(async move {
        while slow_write.write_all(b"a").await.is_ok() {
            tokio::time::sleep(BRIEFLY).await;
        }
    });
    let mut rest = Vec::new();
    let _ = timeout(SOON, slow_read.read_to_end(&mut rest))
        .await
        .unwrap();
    for client in [&mut silent, &mut half, &mut second_half] {
        assert!(closed(client, SOON).await);
    }
    trickle.await.unwrap();

    tokio::time::sleep(limits(0).head * 3).await;
    assert!(!closed(&mut film, BRIEFLY).await);
    idle.write_all(QUICK).await.unwrap();
    assert!(answer(&mut idle).await.ends_with("quick"));
}

/// DIFF-124
#[tokio::test]
async fn unfinished_heads_make_room_first_and_a_signed_in_request_never_does() {
    let limits = Limits {
        head: Duration::from_secs(60),
        ..limits(4)
    };
    let server = start(limits).await;
    let mut film = server.open("/film").await;
    let mut public = server.open("/public").await;
    let mut idle = server.open("/quick").await;
    let mut held = Vec::new();
    for _ in 0..20 {
        held.push(server.send(HALF).await);
        // The next one arrives after the server has looked at this one.
        assert!(server.open("/quick").await.peer_addr().is_ok());
    }
    assert!(closed(&mut held[0], SOON).await);
    assert!(!closed(&mut film, BRIEFLY).await);

    // Without unfinished heads the idle ones go, then requests of strangers.
    let mut films = Vec::new();
    for _ in 0..3 {
        films.push(server.open("/film").await);
    }
    assert!(closed(&mut idle, SOON).await);
    assert!(closed(&mut public, SOON).await);
    let mut refused = server.send(QUICK).await;
    assert!(closed(&mut refused, SOON).await);
    for client in films.iter_mut().chain([&mut film]) {
        assert!(!closed(client, BRIEFLY).await);
    }
}

/// DIFF-124
#[tokio::test]
async fn an_upload_may_take_long_but_not_stop() {
    let server = start(limits(10)).await;
    let head = b"POST /upload HTTP/1.1\r\nhost: x\r\ncontent-length: 30\r\n\r\n";
    let mut client = server.send(head).await;
    let started = Instant::now();
    while started.elapsed() < limits(0).upload_pause * 3 / 2 {
        client.write_all(b"a").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    client.write_all(&[b'a'; 30]).await.unwrap();
    assert!(answer(&mut client).await.contains("got 30"));

    let mut client = server.send(head).await;
    client.write_all(b"a").await.unwrap();
    assert!(answer(&mut client).await.contains("gave up"));
}

/// A listener without file descriptors while more than two connections are open.
struct Exhausted(TcpListener, std::sync::Arc<std::sync::atomic::AtomicUsize>);

struct Counted(TcpStream, std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.1.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl Accept for Exhausted {
    type Io = Counted;
    async fn next(&self) -> io::Result<(Counted, Option<IpAddr>)> {
        if self.1.load(std::sync::atomic::Ordering::SeqCst) > 2 {
            return Err(rustix::io::Errno::MFILE.into());
        }
        let (io, peer) = self.0.accept().await?;
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok((Counted(io, Arc::clone(&self.1)), Some(peer.ip())))
    }
}

#[tokio::test]
async fn running_out_of_file_descriptors_closes_what_can_be_spared() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let listener = Exhausted(listener, Arc::default());
    let limits = Limits {
        head: Duration::from_secs(60),
        ..limits(100)
    };
    let stop = watch::Sender::new(false);
    let task = tokio::spawn(serve(listener, router(), limits, stop.subscribe()));
    let server = Server {
        address,
        stop,
        task,
    };
    let mut film = server.open("/film").await;
    let mut held = Vec::new();
    for _ in 0..10 {
        held.push(server.send(HALF).await);
    }
    server.open("/quick").await;
    assert!(!closed(&mut film, BRIEFLY).await);
}

#[tokio::test]
async fn stopping_waits_for_requests_but_not_for_clients_that_send_none() {
    let limits = Limits {
        head: Duration::from_secs(60),
        ..limits(10)
    };
    let server = start(limits).await;
    let _silent = server.send(b"").await;
    let _half = server.send(HALF).await;
    let _idle = server.open("/quick").await;
    let mut upload = server
        .send(b"POST /upload HTTP/1.1\r\nhost: x\r\ncontent-length: 2\r\n\r\na")
        .await;
    tokio::time::sleep(BRIEFLY).await;
    server.stop.send_replace(true);
    tokio::time::sleep(BRIEFLY).await;
    assert!(TcpStream::connect(server.address).await.is_err());
    upload.write_all(b"a").await.unwrap();
    assert!(answer(&mut upload).await.contains("got 2"));
    timeout(SOON, server.task).await.expect("stops").unwrap();
}
