//! An answer in the middle of an upload has to arrive, whoever gives it.
mod support;

use std::time::Duration;

use axum::http::StatusCode;
use support::{binary::Binary, host::StubHost};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener};
use tokio::time::timeout;

/// Far more than the socket buffers hold.
const LENGTH: usize = 16 << 20;

#[tokio::test]
async fn a_client_that_sends_everything_first_still_reads_the_refusal() {
    let dir = support::TempDir::new("refusal");
    let upstream = dir.path().join("module.sock");
    let listener = UnixListener::bind(&upstream).unwrap();
    let refuse = || async { (StatusCode::PAYLOAD_TOO_LARGE, "too large") };
    let module = axum::Router::new().fallback(refuse);
    tokio::spawn(async move { axum::serve(listener, module).await });
    let host = StubHost::start(dir.path(), "configured");
    host.configure(|stored| {
        stored.user = "fixture".into();
        stored.hash = support::password_hash("value");
    });
    host.publish("catalog", 1, "ready", &upstream);
    let binary = Binary::start(dir.path(), &host, &[]).await;
    binary.ready(dir.path()).await;

    let admin = support::basic_header("fixture", "value");
    for (authorization, status, detail) in [
        (admin.as_str(), "413 Payload Too Large", "too large"),
        ("Bearer expired", "401 Unauthorized", "{"),
    ] {
        let mut client = TcpStream::connect(("127.0.0.1", binary.port))
            .await
            .unwrap();
        let head = format!(
            "POST /api/folder/delete HTTP/1.1\r\nhost: x\r\nauthorization: {authorization}\r\n\
             content-type: application/json\r\ncontent-length: {LENGTH}\r\n\r\n"
        );
        client.write_all(head.as_bytes()).await.unwrap();
        let sent = timeout(Duration::from_secs(20), client.write_all(&vec![0; LENGTH])).await;
        sent.expect("the upload is read").expect("no reset");
        let mut reply = Vec::new();
        let read = timeout(Duration::from_secs(20), client.read_to_end(&mut reply)).await;
        read.expect("the connection ends").expect("no reset");
        let reply = String::from_utf8(reply).unwrap();
        assert!(reply.starts_with(&format!("HTTP/1.1 {status}")), "{reply}");
        assert!(reply.contains(detail), "{reply}");
    }
}
