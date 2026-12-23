//! End-to-end internal IPC over a real Unix domain socket (task card C7).
//!
//! The unit tests in `src/` cover the parsing rules; these cover the wire. The
//! interesting assertions are the negative ones:
//!
//! * a request without `X-MT-Internal-Token` gets `401` **and never reaches the
//!   handler**, which is what makes the token a boundary rather than a hint;
//! * a request whose `X-MT-Auth` the gateway downgraded gets `403` from the level
//!   check, even though the token is valid;
//! * duplicate `Content-Length` and `Transfer-Encoding` are refused, because those
//!   are the two request-smuggling shapes;
//! * the socket's parent directory is `0700`, so another container process cannot
//!   connect and skip the gateway.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mt_ipc::server::{auth_error_response, read_request};
use mt_ipc::{AuthLevel, Endpoint, InternalClient, Request, Response, Server, ServerConfig};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A temporary directory that cleans itself up.
struct TempDir(tempfile::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(
            tempfile::Builder::new()
                .prefix(tag)
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap(),
        )
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
}

fn config(dir: &TempDir) -> ServerConfig {
    ServerConfig::new(
        Endpoint::new(dir.socket("x.sock")).unwrap(),
        TOKEN.as_bytes(),
    )
}

#[test]
fn preserves_existing_files_and_symlinks() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new("file");
    let path = dir.socket("x.sock");
    std::fs::write(&path, b"original").unwrap();
    assert!(Server::bind(config(&dir)).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    let link = dir.socket("link.sock");
    symlink(&path, &link).unwrap();
    assert!(Server::bind(ServerConfig::new(Endpoint::new(&link).unwrap(), vec![])).is_err());
    assert_eq!(std::fs::read_link(&link).unwrap(), path);
}

#[test]
fn duplicate_bind_preserves_the_live_inode_and_acceptor() {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = TempDir::new("active");
    let path = dir.socket("x.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let inode = std::fs::symlink_metadata(&path).unwrap().ino();
    assert!(Server::bind(config(&dir)).is_err());
    assert_eq!(std::fs::symlink_metadata(&path).unwrap().ino(), inode);
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let _peer = UnixStream::connect(&path).unwrap();
    assert!(listener.accept().is_ok());
}

#[test]
fn two_starters_reclaim_one_stale_socket_once() {
    let dir = TempDir::new("stale");
    drop(std::os::unix::net::UnixListener::bind(dir.socket("x.sock")).unwrap());
    let start = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let bind = || {
            start.wait();
            Server::bind(config(&dir))
        };
        let peer = scope.spawn(bind);
        let local = bind();
        [local, peer.join().unwrap()]
    });
    let server = match results {
        [Ok(server), Err(mt_ipc::IpcError::Io(e))] | [Err(mt_ipc::IpcError::Io(e)), Ok(server)]
            if e.kind() == std::io::ErrorKind::AddrInUse =>
        {
            server
        }
        _ => panic!("expected one listener and one AddrInUse"),
    };
    assert!(std::os::unix::net::UnixStream::connect(server.endpoint().as_path()).is_ok());
}

#[test]
fn verifies_existing_directory_even_when_creation_is_disabled() {
    let dir = TempDir::new("mode");
    std::fs::set_permissions(dir.0.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
    for create_parent in [true, false] {
        assert!(Server::bind(ServerConfig {
            create_parent,
            ..config(&dir)
        })
        .is_err());
        assert!(!dir.socket("x.sock").exists());
    }
}

#[test]
fn zero_call_budget_expires_before_connecting() {
    let dir = TempDir::new("zero");
    let client =
        InternalClient::new(config(&dir).endpoint, TOKEN).with_timeout(std::time::Duration::ZERO);
    let err = client.post("/internal/state", "{}").unwrap_err();
    assert!(
        matches!(err, mt_ipc::IpcError::Io(ref e) if e.kind() == std::io::ErrorKind::TimedOut),
        "{err}"
    );
}

/// Run one server connection on a thread, returning a handle.
fn serve_one(
    server: Server,
    handler: impl Fn(&Request) -> Response + Send + 'static,
    requests_seen: Arc<AtomicUsize>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let wrapped = move |request: &Request| {
            requests_seen.fetch_add(1, Ordering::SeqCst);
            handler(request)
        };
        let _ = server.serve_one(wrapped);
    })
}

#[test]
fn a_token_bearing_request_reaches_the_handler() {
    let dir = TempDir::new("happy");
    let endpoint = Endpoint::new(dir.socket("m.sock")).unwrap();
    let server = Server::bind(ServerConfig::new(endpoint.clone(), TOKEN.as_bytes())).unwrap();

    let seen = Arc::new(AtomicUsize::new(0));
    let handle = serve_one(
        server,
        |request| Response::json(format!("{{\"path\":\"{}\"}}", request.path())),
        Arc::clone(&seen),
    );

    let client = InternalClient::new(endpoint, TOKEN).with_request_id("01J8ZZZZ");
    let response = client.get("/internal/health").unwrap();
    handle.join().unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.text(), "{\"path\":\"/internal/health\"}");
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[test]
fn a_request_without_the_token_is_refused_before_the_handler_runs() {
    let dir = TempDir::new("no-token");
    let endpoint = Endpoint::new(dir.socket("m.sock")).unwrap();
    let server = Server::bind(ServerConfig::new(endpoint.clone(), TOKEN.as_bytes())).unwrap();

    let seen = Arc::new(AtomicUsize::new(0));
    let handle = serve_one(
        server,
        |_request| Response::json("{\"reached\":true}"),
        Arc::clone(&seen),
    );

    // Empty token: the header is present but wrong.
    let client = InternalClient::new(endpoint, "");
    let response = client.get("/internal/health").unwrap();
    handle.join().unwrap();

    assert_eq!(response.status, 401);
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "the handler ran for an unauthenticated request"
    );
}

#[test]
fn a_wrong_token_is_refused() {
    let dir = TempDir::new("bad-token");
    let endpoint = Endpoint::new(dir.socket("m.sock")).unwrap();
    let server = Server::bind(ServerConfig::new(endpoint.clone(), TOKEN.as_bytes())).unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let handle = serve_one(server, |_request| Response::json("{}"), Arc::clone(&seen));

    let client = InternalClient::new(endpoint, "ffffffffffffffffffffffffffffffff");
    let response = client.get("/internal/ready").unwrap();
    handle.join().unwrap();

    assert_eq!(response.status, 401);
    assert_eq!(seen.load(Ordering::SeqCst), 0);
}

#[test]
fn a_downgraded_auth_level_is_refused_by_the_route_check() {
    // The gateway is supposed to grant `app` for an app route. If it grants `public`
    // (a gateway bug, or a gateway that was replaced by something malicious), the
    // module must still refuse. This is the "双重保险" of 03 section 3.2.
    let dir = TempDir::new("downgrade");
    let endpoint = Endpoint::new(dir.socket("m.sock")).unwrap();
    let server = Server::bind(ServerConfig::new(endpoint.clone(), TOKEN.as_bytes())).unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let handle = serve_one(
        server,
        |request| {
            // A handler that declares `app` for its route.
            match mt_ipc::incoming::authenticate(&request.headers, TOKEN.as_bytes()) {
                Ok(verified) => match mt_ipc::incoming::authorize(
                    &request.headers,
                    TOKEN.as_bytes(),
                    AuthLevel::App,
                ) {
                    Ok(_) => Response::json(format!("{{\"auth\":\"{}\"}}", verified.auth.as_str())),
                    Err(error) => auth_error_response(error),
                },
                Err(error) => auth_error_response(error),
            }
        },
        Arc::clone(&seen),
    );

    // Send a hand-built request: the `InternalClient` cannot set `X-MT-Auth`, so the
    // test writes the wire bytes directly.
    let stream = std::os::unix::net::UnixStream::connect(endpoint.as_path()).unwrap();
    let mut stream = stream;
    stream
        .write_all(
            format!(
                "GET /api/secret HTTP/1.1\r\nHost: mediatree\r\nX-MT-Internal-Token: {TOKEN}\r\nX-MT-Auth: public\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut status = String::new();
    reader.read_line(&mut status).unwrap();
    handle.join().unwrap();

    assert!(
        status.contains("403"),
        "expected 403 for a downgraded route, got {status:?}"
    );
    // The handler did run: it is the one that refuses. That is the intended shape -
    // token verification passed, the level check is the handler's job.
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[test]
fn the_run_directory_is_private() {
    // 03 section 3.1: `/run/mediatree` is mode 0700. A world-readable directory would
    // let any process in the container connect to a module socket and bypass the
    // gateway's authentication entirely.
    let dir = TempDir::new("perms");
    let socket_path = dir.socket("nested/1.sock");
    let endpoint = Endpoint::new(&socket_path).unwrap();
    let _server = Server::bind(ServerConfig::new(endpoint, TOKEN.as_bytes())).unwrap();

    let parent = socket_path.parent().unwrap();
    let mode = std::fs::metadata(parent).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "socket directory mode was {mode:o}");
    assert_eq!(
        std::fs::symlink_metadata(socket_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn a_duplicate_content_length_is_refused() {
    // The canonical request-smuggling shape: two `Content-Length` headers, where the
    // gateway and a backend disagree about which one applies.
    let request = b"POST /internal/events/publish HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 5\r\n\r\nhello";
    let mut reader = BufReader::new(&request[..]);
    let error = read_request(&mut reader).unwrap_err();
    assert!(
        format!("{error}").contains("duplicate Content-Length"),
        "{error}"
    );
}

#[test]
fn a_transfer_encoding_body_is_refused() {
    let request =
        b"POST /internal/events/publish HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    let mut reader = BufReader::new(&request[..]);
    let error = read_request(&mut reader).unwrap_err();
    assert!(format!("{error}").contains("chunked"), "{error}");
}

#[test]
fn a_folded_header_is_refused() {
    // Obsolete line folding: `X-MT-Auth: public` continued on the next line. A parser
    // that accepts it can be made to see a different header set than the gateway.
    let request = b"GET /internal/health HTTP/1.1\r\nX-MT-Auth: app\r\n continued\r\n\r\n";
    let mut reader = BufReader::new(&request[..]);
    let error = read_request(&mut reader).unwrap_err();
    assert!(format!("{error}").contains("folded"), "{error}");
}

#[test]
fn an_oversized_body_is_refused_before_buffering_it() {
    let request = format!(
        "POST /internal/x HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
        mt_ipc::server::MAX_BODY + 1
    );
    let mut reader = BufReader::new(request.as_bytes());
    let error = read_request(&mut reader).unwrap_err();
    assert!(format!("{error}").contains("request body"), "{error}");
}

#[test]
fn an_http_2_preface_is_refused() {
    let request = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
    let mut reader = BufReader::new(&request[..]);
    let error = read_request(&mut reader).unwrap_err();
    assert!(format!("{error}").contains("version"), "{error}");
}

#[test]
fn a_request_with_an_extra_token_on_the_request_line_is_refused() {
    let request = b"GET /internal/health HTTP/1.1 junk\r\n\r\n";
    let mut reader = BufReader::new(&request[..]);
    let error = read_request(&mut reader).unwrap_err();
    assert!(format!("{error}").contains("extra tokens"), "{error}");
}

#[test]
fn a_body_is_read_and_forwarded_verbatim() {
    let dir = TempDir::new("post");
    let endpoint = Endpoint::new(dir.socket("m.sock")).unwrap();
    let server = Server::bind(ServerConfig::new(endpoint.clone(), TOKEN.as_bytes())).unwrap();
    let handle = serve_one(
        server,
        |request| {
            // Report the length and a sha-free fingerprint rather than the payload:
            // embedding the body in JSON would need escaping, and the assertion this
            // test makes is "the bytes arrived unchanged", not "the handler can
            // serialize".
            let body = String::from_utf8_lossy(&request.body);
            Response::json(format!(
                "{{\"len\":{},\"intact\":{}}}",
                request.body.len(),
                body.contains("scan.completed") && body.contains("\"type\"")
            ))
        },
        Arc::new(AtomicUsize::new(0)),
    );

    let payload = "{\"type\":\"scan.completed\"}";
    let client = InternalClient::new(endpoint, TOKEN);
    let response = client.post("/internal/events/publish", payload).unwrap();
    handle.join().unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(
        response.text(),
        format!("{{\"len\":{},\"intact\":true}}", payload.len())
    );
}
