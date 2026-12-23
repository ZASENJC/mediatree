//! Compare the same HTTP module directly and through the shipped binary.
mod support;

use std::time::Duration;
use support::{binary::Binary, host::StubHost};
use tokio::{process::Command, time::timeout};

// Both ends use standard HTTP/1.1 implementations. The event is set only after
// the handler has flushed the complete final response to its actual socket.
const COMPARE: &str = r#"
import http.client, http.server, queue, socket, socketserver, sys, threading, time

upstream, port, auth, status_text, mode = sys.argv[1:]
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
    for label, address in [('direct', upstream), ('gateway TCP', int(port))]:
        flushed.clear()
        worker = threading.Thread(target=module.handle_request, daemon=True)
        worker.start()
        client = (Client(address, timeout=6) if isinstance(address, str) else
                  http.client.HTTPConnection('127.0.0.1', address, timeout=6))
        try:
            client.putrequest('GET' if partial else 'POST', '/api/folders' if partial else '/api/folder/delete')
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
    let upstream = dir.path().join("up.sock");
    let host = StubHost::start(dir.path(), "configured");
    host.configure(|stored| {
        stored.user = "fixture".into();
        stored.hash = support::password_hash("value");
    });
    host.publish("catalog", 1, "ready", &upstream);
    let binary = Binary::start(dir.path(), &host, &[]).await;
    binary.ready(dir.path()).await;
    // The first use of a password costs a slow hash. The comparison is about the transport.
    let basic = support::basic_header("fixture", "value");
    let headers = [("authorization", basic.as_str())];
    let known = support::call(binary.port, "POST", "/api/media-token", &headers, "").await;
    assert_eq!(known.status, 200);
    let output = timeout(
        Duration::from_secs(20),
        Command::new("python3")
            .args(["-I", "-c", COMPARE])
            .arg(upstream)
            .arg(binary.port.to_string())
            .arg(&basic)
            .arg(status.to_string())
            .arg(mode)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("HTTP comparison finished")
    .unwrap();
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
