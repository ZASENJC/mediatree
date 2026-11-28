//! Compare the same HTTP module directly and through the release binary's host route.
mod support;

use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

// Both ends use standard HTTP/1.1 implementations. The event is set only after
// the handler has flushed the complete final response to its actual socket.
const COMPARE: &str = r#"
import http.client, http.server, queue, socket, socketserver, sys, threading, time

upstream, gateway, port, auth, status_text, mode = sys.argv[1:]
status = int(status_text)
partial = status == 206
flushed = threading.Event()
received = queue.Queue()

class Module(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def address_string(self):
        return "local UDS peer"

    def handle_upload(self):
        self.connection.settimeout(6)
        assert self.headers['Content-Length'] == '2'
        first = self.rfile.read(1)
        assert first == b'a', first
        self.send_response(status)
        if partial:
            assert self.headers['Range'] == 'bytes=0-0'
            self.send_header('Content-Range', 'bytes 0-0/2')
            self.send_header('Content-Length', '1')
        self.end_headers()
        if partial:
            self.wfile.write(b'x')
        self.wfile.flush()
        flushed.set()
        received.put(first + self.rfile.read(1))
        self.close_connection = True

    do_POST = do_GET = handle_upload

class Client(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.host)

def check_response(client):
    with client.getresponse() as response:
        assert response.status == status, response.status
        if partial:
            assert response.getheader('Content-Range') == 'bytes 0-0/2'
        assert response.read() == (b'x' if partial else b'')

with socketserver.UnixStreamServer(upstream, Module) as module:
    for label, address in [('direct', upstream), ('gateway UDS', gateway), ('gateway TCP', int(port))]:
        flushed.clear()
        worker = threading.Thread(target=module.handle_request, daemon=True)
        worker.start()
        client = (Client(address, timeout=6) if isinstance(address, str) else
                  http.client.HTTPConnection('127.0.0.1', address, timeout=6))
        try:
            client.putrequest('GET' if partial else 'POST', '/api/version' if partial else '/api/config')
            client.putheader('Authorization', auth)
            client.putheader('Content-Length', '2')
            if partial:
                client.putheader('Range', 'bytes=0-0')
            client.endheaders(b'a')
            with client.sock.dup() as upload:
                assert flushed.wait(6), 'module did not flush final response'
                if mode == 'slow':
                    time.sleep(1.4)
                else:
                    check_response(client)
                    if mode == 'read-then-slow':
                        time.sleep(1.4)
                if mode == 'disconnect':
                    client.close()
                    upload.close()
                    actual = received.get(timeout=6)
                    print(f'{label}: HTTP {status}, explicit disconnect, module received {actual!r}', flush=True)
                    assert actual == b'a', actual
                    continue
                write_error = None
                try:
                    upload.sendall(b'b')
                except (BrokenPipeError, ConnectionResetError) as error:
                    write_error = str(error)
                if mode == 'slow':
                    check_response(client)
                actual = received.get(timeout=6)
                print(f'{label}: HTTP {status}, {mode}, module received {actual!r}', flush=True)
                assert actual == b'ab', (label, actual, write_error)
                assert write_error is None, write_error
        finally:
            client.close()
        worker.join(6)
        assert not worker.is_alive()
"#;

async fn compare(status: u16, mode: &str) {
    let dir = support::TempDir::new("slow-upload");
    let config = serde_json::json!({
        "auth_user": "fixture",
        "auth_password_hash": mt_auth::legacy_sha256("value"),
    });
    dir.write("config.json", &serde_json::to_vec(&config).unwrap());
    let edge = dir.path().join("gw.sock");
    let upstream = dir.path().join("up.sock");
    let mut gateway = Command::new(env!("CARGO_BIN_EXE_mt-gateway"));
    gateway
        .env_clear()
        .env("MT_DATA_DIR", dir.path())
        .env("MT_SOCKET", &edge)
        .env("MT_HOST_SOCKET", &upstream)
        .env("MT_INTERNAL_TOKEN", support::INTERNAL_TOKEN)
        .env("MT_LISTEN", "127.0.0.1:0")
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        gateway.env("LLVM_PROFILE_FILE", profile);
    }
    let mut gateway = gateway.spawn().unwrap();
    let mut startup = BufReader::new(gateway.stderr.take().unwrap()).lines();
    let port = timeout(Duration::from_secs(5), async {
        while let Some(line) = startup.next_line().await.unwrap() {
            if let Some(address) = line.strip_prefix("mt-gateway: HTTP 监听 ") {
                return address.parse::<std::net::SocketAddr>().unwrap().port();
            }
        }
        panic!("gateway exited before binding its TCP port");
    })
    .await
    .expect("binary listens on loopback");
    timeout(Duration::from_secs(5), async {
        while !edge.exists() {
            assert!(gateway.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("gateway listens");
    let output = timeout(
        Duration::from_secs(20),
        Command::new("python3")
            .args(["-I", "-c", COMPARE])
            .arg(upstream)
            .arg(edge)
            .arg(port.to_string())
            .arg(support::basic_header("fixture", "value"))
            .arg(status.to_string())
            .arg(mode)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("HTTP comparison finished")
    .unwrap();
    gateway.kill().await.unwrap();
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn slow_upload_after_204() {
    compare(204, "slow").await;
}

#[tokio::test]
async fn slow_upload_after_206() {
    compare(206, "slow").await;
}

#[tokio::test]
async fn client_reads_204_before_sending_tail() {
    compare(204, "response-first").await;
}

#[tokio::test]
async fn client_reads_206_before_sending_tail() {
    compare(206, "response-first").await;
}

#[tokio::test]
async fn response_eof_then_slow_tail_is_delivered_for_204_and_206() {
    for status in [204, 206] {
        compare(status, "read-then-slow").await;
    }
}

#[tokio::test]
async fn disconnect_after_an_early_result_releases_the_module_request() {
    compare(204, "disconnect").await;
}
