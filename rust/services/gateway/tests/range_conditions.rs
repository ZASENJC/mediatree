//! Compare conditional Range requests directly to a preencoded Axum resource and over the edge.
mod support;

use axum::{
    body::Body,
    extract::Request,
    http::{header, Response, StatusCode},
    routing::get,
    Router,
};
use gateway::routing::ModuleEndpoint;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use support::{Harness, HarnessConfig};
use tokio::{
    net::{TcpListener, UnixListener},
    process::Command,
    task::JoinSet,
};

const PATH: &str = "/api/version";
const TAG: &str = "\"sample-v3\"";
const MODIFIED: &str = "Wed, 21 Oct 2015 07:28:00 GMT";

// RFC 9110 §13.2.2: evaluate validators on the selected representation before applying Range.
fn resource(request: Request, encoded: &[u8], calls: &AtomicUsize) -> Response<Body> {
    let reply = Response::builder()
        .header(header::ETAG, TAG)
        .header(header::LAST_MODIFIED, MODIFIED)
        .header(header::CACHE_CONTROL, "public, max-age=600")
        .header(header::VARY, "Origin, Accept-Encoding")
        .header("x-origin-call", calls.fetch_add(1, Ordering::SeqCst) + 1);
    let fields = request.headers();
    assert_eq!(fields[header::ACCEPT_ENCODING], "gzip, identity;q=0");
    let matched = match fields.get(header::IF_NONE_MATCH) {
        Some(tag) => tag == TAG,
        None => fields
            .get(header::IF_MODIFIED_SINCE)
            .is_some_and(|t| t == MODIFIED),
    };
    if matched {
        let mut reply = reply.status(StatusCode::NOT_MODIFIED);
        if request.uri().query() == Some("coding=explicit") {
            reply = reply.header(header::CONTENT_ENCODING, "gzip");
        }
        return reply.body(Body::empty()).unwrap();
    }
    let reply = reply.header(header::CONTENT_ENCODING, "gzip");
    match fields.get(header::RANGE) {
        None => reply.body(Body::from(encoded.to_vec())).unwrap(),
        Some(range) if range == "bytes=0-2" => reply
            .status(StatusCode::PARTIAL_CONTENT)
            .header(
                header::CONTENT_RANGE,
                format!("bytes 0-2/{}", encoded.len()),
            )
            .body(Body::from(encoded[..3].to_vec()))
            .unwrap(),
        Some(_) => reply
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{}", encoded.len()))
            .body(Body::empty())
            .unwrap(),
    }
}

// http.client reads the actual HTTP framing, including a sparse, empty 304.
const CLIENT: &str = r#"
import contextlib, gzip, http.client, socket, sys
sock, port, kind = sys.argv[1:]
class UnixClient(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(sock)
clients = [lambda: UnixClient('localhost', timeout=4),
           lambda: http.client.HTTPConnection('127.0.0.1', int(port), timeout=4)]
calls = 0
direct_metadata = {}
for index, client in enumerate(clients):
    def fetch(path, fields, expected):
        global calls
        with contextlib.closing(client()) as conn:
            conn.request('GET', path, headers={'Accept-Encoding': 'gzip, identity;q=0', **fields})
            with conn.getresponse() as reply:
                data = reply.read()
                assert reply.status == expected, (path, fields, reply.status, expected, data)
                calls += 1
                assert int(reply.getheader('X-Origin-Call')) == calls
                return {k.lower(): reply.getheader(k) for k in reply.headers}, data
    for path in ['/api/version', '/api/version?coding=explicit']:
        full, wire = fetch(path, {}, 200)
        assert gzip.decompress(wire) == b'hello world' and full['content-encoding'] == 'gzip'
        tag, date = full['etag'], full['last-modified']
        assert tag == '"sample-v3"'
        if kind == 'tag':
            current = {'If-None-Match': tag}
            stale = {'If-None-Match': '"old"'}
        else:
            current = {'If-Modified-Since': date}
            stale = {'If-Modified-Since': 'Wed, 21 Oct 2015 07:27:59 GMT'}
        for span in ['bytes=0-2', 'bytes=99-100']:
            cached, body = fetch(path, {**current, 'Range': span}, 304)
            assert body == b'' and 'content-range' not in cached and 'content-length' not in cached
            assert cached.get('content-encoding') == ('gzip' if '?' in path else None)
            selected = tuple(cached[key] for key in ['etag','last-modified','cache-control','vary'])
            assert selected == tuple(full[key] for key in ['etag','last-modified','cache-control','vary'])
            if index == 0:
                direct_metadata[(path,span)] = selected
            else:
                assert selected == direct_metadata[(path,span)], (path,span,selected,direct_metadata)
        part, body = fetch(path, {**stale, 'Range': 'bytes=0-2'}, 206)
        assert body == wire[:3] and int(part['content-length']) == 3
        assert part['content-range'] == 'bytes 0-2/' + str(len(wire))
        assert part['etag'] == tag and part['content-encoding'] == 'gzip'
"#;

async fn compare(kind: &str) {
    let harness = Harness::start(HarnessConfig::default()).await;
    let path = harness.dir.path().join("origin.sock");
    let socket = UnixListener::bind(&path).unwrap();
    harness
        .gateway
        .swap_module(ModuleEndpoint::new("host", 1, path.to_string_lossy()));
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let encoded = gateway::compression::gzip(b"hello world");
    let app = Router::new().route(
        PATH,
        get(move |request| std::future::ready(resource(request, &encoded, &count))),
    );
    let edge = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = edge.local_addr().unwrap().port();
    let mut servers = JoinSet::new();
    servers.spawn(async move { axum::serve(socket, app).await.unwrap() });
    servers.spawn(async move { axum::serve(edge, harness.router).await.unwrap() });
    let output = Command::new("python3")
        .args([
            "-I",
            "-c",
            CLIENT,
            path.to_str().unwrap(),
            &port.to_string(),
            kind,
        ])
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 16);
}

#[tokio::test]
async fn range_with_etag_revalidates_the_preencoded_resource_once() {
    compare("tag").await;
}

#[tokio::test]
async fn range_with_date_revalidates_the_preencoded_resource_once() {
    compare("date").await;
}

#[tokio::test]
async fn local_range_with_wildcard_revalidates_existing_files_only() {
    let harness = Harness::start(HarnessConfig::default().with_index("<html></html>")).await;
    harness
        .dir
        .write("dist/assets/site.css", b"body { color: black; }");
    for method in ["GET", "HEAD"] {
        for (path, expected) in [
            ("/assets/missing.css", StatusCode::NOT_FOUND),
            ("/assets/site.css", StatusCode::NOT_MODIFIED),
        ] {
            let (status, fields, body) = harness
                .request(
                    method,
                    path,
                    &[("range", "bytes=0-2"), ("if-none-match", "*")],
                    None,
                )
                .await;
            assert_eq!(status, expected, "{method} {path}");
            if status == StatusCode::NOT_MODIFIED {
                assert_eq!(
                    fields["cache-control"],
                    "public, max-age=31536000, immutable"
                );
                assert!(!fields.contains_key("etag"));
                assert!(!fields.contains_key("content-range"));
                assert!(body.is_empty());
            }
        }
    }
}
