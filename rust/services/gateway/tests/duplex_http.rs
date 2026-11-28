//! HTTP/1.1 comparisons through the production router and directly to the same Axum app.
mod support;

use axum::{body::Body, http::StatusCode, response::IntoResponse, routing::any, Router};
use bytes::Bytes;
use futures_util::{stream, StreamExt};
use gateway::routing::ModuleEndpoint;
use std::{convert::Infallible, process::Stdio, time::Duration};
use tokio::{
    net::{TcpListener, UnixListener},
    process::Command,
    task::JoinSet,
    time::timeout,
};

#[derive(Clone, Copy)]
enum Reply {
    Duplex,
    Empty,
    Partial,
}

async fn module(reply: Reply, body: Body) -> axum::response::Response {
    let mut upload = body.into_data_stream();
    assert_eq!(upload.next().await.unwrap().unwrap().as_ref(), b"{");
    match reply {
        Reply::Duplex => {
            let progress =
                stream::once(async { Ok::<_, Infallible>(Bytes::from_static(b"progress\n")) });
            let result = stream::once(async move {
                assert_eq!(upload.next().await.unwrap().unwrap().as_ref(), b"}");
                assert!(upload.next().await.is_none());
                Ok(Bytes::from_static(b"result\n"))
            });
            Body::from_stream(progress.chain(result)).into_response()
        }
        // End the application read and request connection closure after this response.
        // A status code alone says nothing about whether the application still reads.
        Reply::Empty => (StatusCode::NO_CONTENT, [("connection", "close")]).into_response(),
        Reply::Partial => (
            StatusCode::PARTIAL_CONTENT,
            [("connection", "close"), ("content-range", "bytes 0-0/2")],
            "x",
        )
            .into_response(),
    }
}

// http.client decodes HTTP framing and reports truncated chunked responses as IncompleteRead.
// No package installation or secondary client build is needed.
const CLIENT: &str = r#"
import http.client, socket, sys
address, case, auth = sys.argv[1:]
class UnixHTTPConnection(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(address)
if address.startswith('/'):
    c = UnixHTTPConnection('localhost', timeout=3)
else:
    c = http.client.HTTPConnection('127.0.0.1', int(address), timeout=3)
try:
    partial = case == 'partial'
    c.putrequest('GET' if partial else 'POST', '/api/version' if partial else '/api/config')
    c.putheader('Authorization', auth)
    c.putheader('Content-Length', '2')
    c.putheader('Content-Type', 'application/json')
    if partial:
        c.putheader('Range', 'bytes=0-0')
    c.endheaders(b'{')
    # Keep a handle to this same connection even if getresponse handles Connection: close.
    with c.sock.dup() as upload:
        with c.getresponse() as r:
            expected = {'duplex': 200, 'empty': 204, 'partial': 206}[case]
            assert r.status == expected, (expected, r.status)
            if case == 'duplex':
                assert r.readline() == b'progress\n'
                upload.sendall(b'}')
                assert r.read() == b'result\n'
            else:
                if partial:
                    assert r.getheader('Content-Range') == 'bytes 0-0/2'
                assert r.read() == (b'x' if partial else b'')
                # Final reply was delivered before the client released the last byte.
                try:
                    upload.sendall(b'}')
                except (BrokenPipeError, ConnectionResetError):
                    pass  # The upstream explicitly requested close after its final response.
            assert r.read(1) == b''
finally:
    c.close()
"#;

async fn client(address: &str, case: &str, via: &str) {
    let output = timeout(
        Duration::from_secs(8),
        Command::new("python3")
            .args([
                "-I",
                "-c",
                CLIENT,
                address,
                case,
                &support::basic_header("fixture", "value"),
            ])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("HTTP client fail guard")
    .expect("start Python standard HTTP client");
    assert!(
        output.status.success(),
        "{case} {via}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    eprintln!("{case} {via}: complete response and normal HTTP EOF");
}

async fn compare(reply: Reply, case: &str) {
    let harness = support::Harness::start(support::HarnessConfig {
        auth: gateway::AuthConfig {
            user: "fixture".into(),
            password: "value".into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .await;
    let path = harness.dir.path().join("up.sock");
    let socket = UnixListener::bind(&path).unwrap();
    harness
        .gateway
        .swap_module(ModuleEndpoint::new("host", 1, path.to_str().unwrap()));
    let app = Router::new().fallback(any(move |body: Body| module(reply, body)));
    let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addresses = [direct.local_addr().unwrap(), edge.local_addr().unwrap()];
    let mut servers = JoinSet::new();
    let upstream = app.clone();
    servers.spawn(async move { axum::serve(socket, upstream).await.unwrap() });
    servers.spawn(async move { axum::serve(direct, app).await.unwrap() });
    servers.spawn(async move { axum::serve(edge, harness.router).await.unwrap() });
    client(&addresses[0].port().to_string(), case, "direct").await;
    client(&addresses[1].port().to_string(), case, "gateway").await;
    // Exercise production config and route registration as well, on an isolated UDS.
    let dir = support::TempDir::new("duplex-bin");
    dir.write("config.json", &serde_json::to_vec(&serde_json::json!({"auth_user":"fixture", "auth_password_hash":mt_auth::legacy_sha256("value")})).unwrap());
    let socket = dir.path().join("gw.sock");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mt-gateway"));
    cmd.env_clear()
        .env("MT_DATA_DIR", dir.path())
        .env("MT_SOCKET", &socket)
        .env("MT_HOST_SOCKET", &path)
        .env("MT_INTERNAL_TOKEN", support::INTERNAL_TOKEN)
        .env("MT_LISTEN", "")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    let mut child = cmd.spawn().unwrap();
    timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            assert!(child.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("binary listens");
    client(socket.to_str().unwrap(), case, "production binary").await;
    child.kill().await.unwrap();
    servers.shutdown().await;
}

#[tokio::test]
async fn result_after_upload_tail_reaches_http_eof() {
    compare(Reply::Duplex, "duplex").await;
}

#[tokio::test]
async fn completed_204_reaches_client_waiting_to_send_tail() {
    compare(Reply::Empty, "empty").await;
}

#[tokio::test]
async fn completed_206_reaches_client_waiting_to_send_tail() {
    compare(Reply::Partial, "partial").await;
}
