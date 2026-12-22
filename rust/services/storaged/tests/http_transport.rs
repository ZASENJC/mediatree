//! The internal interface over its real transport, a Unix socket.

mod support;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value as Json};
use storaged::auth::RootKey;
use storaged::http::{self, AppState, BODY_LIMIT_BYTES, MAX_WAITING_REQUESTS};
use storaged::lease::MIN_TTL_MS;
use storaged::Service;
use support::Scratch;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

fn root() -> RootKey {
    RootKey::new([7; 32])
}

struct Server {
    socket: PathBuf,
    service: Arc<Service>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<std::io::Result<()>>,
}

async fn start(scratch: &Scratch) -> Server {
    let service = Arc::new(support::service(scratch));
    let socket = scratch.join("run/storaged/1.sock");
    let (stop, stopped) = oneshot::channel::<()>();
    let state = AppState::new(service.clone(), root());
    let path = socket.clone();
    let task = tokio::spawn(async move {
        http::serve_uds(&path, state, async move {
            let _ = stopped.await;
        })
        .await
    });
    while UnixStream::connect(&socket).is_err() {
        assert!(!task.is_finished(), "the server stopped");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Server {
        socket,
        service,
        stop: Some(stop),
        task,
    }
}

/// `POST` as `module@generation`, with a valid token.
async fn call(server: &Server, caller: &str, path: &str, body: Json) -> (u16, Json) {
    let (module, generation) = caller.split_once('@').unwrap();
    let token = root().token(module, generation.parse().unwrap());
    let headers = format!("X-MT-Module: {caller}\r\nX-MT-Internal-Token: {token}\r\n");
    request(
        &server.socket,
        "POST",
        path,
        &headers,
        body.to_string().into_bytes(),
    )
    .await
}

async fn request(
    socket: &Path,
    method: &str,
    path: &str,
    headers: &str,
    body: Vec<u8>,
) -> (u16, Json) {
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: storaged\r\nConnection: close\r\n\
         Content-Length: {}\r\n{headers}\r\n",
        body.len()
    );
    let socket = socket.to_path_buf();
    let reply = tokio::task::spawn_blocking(move || {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        // A refusal may arrive before the body is sent.
        let _ = stream.write_all(&body);
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        reply
    });
    let reply = String::from_utf8(reply.await.unwrap()).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").expect("a response");
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    let body = serde_json::from_str(body).unwrap_or_else(|_| Json::String(body.to_owned()));
    (status, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_writes_only_what_it_owns() {
    let scratch = Scratch::new("http-owner");
    let server = start(&scratch).await;
    let args = json!({ "args": { "name": "favourites" } });
    let path = "/cmd/catalog.categories.create";
    let (status, body) = call(&server, "catalog@1", path, args.clone()).await;
    assert_eq!((status, &body["result"]["id"]), (200, &json!(1)));

    let (status, body) = call(&server, "scan@1", path, args.clone()).await;
    assert_eq!((status, &body["code"]), (403, &json!("owner_mismatch")));
    assert_eq!(body["detail"], body["message"]);
    let entry = json!({ "name": "catalog.categories.create", "args": args["args"] });
    let (status, _) = call(&server, "scan@1", "/batch", json!([entry])).await;
    assert_eq!(status, 403);
    let (status, _) = call(
        &server,
        "catalog@1",
        "/cmd/admin.migrate",
        json!({ "args": {} }),
    )
    .await;
    assert_eq!(status, 403);
    let (status, body) = call(
        &server,
        "host@1",
        "/cmd/admin.migrate",
        json!({ "args": {} }),
    )
    .await;
    let cleanup = &body["result"]["media_root_cleanup"];
    assert_eq!((status, &cleanup["ran"]), (200, &json!(false)));
    assert_eq!(
        support::rows(&server.service, "SELECT name FROM categories").len(),
        1
    );
}

/// D05: a shared token plus a self-declared module name used to be enough.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_is_worth_nothing_to_another_module_or_generation() {
    let scratch = Scratch::new("http-identity");
    let server = start(&scratch).await;
    let token = root().token("scan", 1);
    let body = json!({ "args": { "name": "x" } }).to_string().into_bytes();
    for headers in [
        String::new(),
        format!("X-MT-Internal-Token: {token}\r\n"),
        "X-MT-Module: catalog@1\r\n".to_owned(),
        format!("X-MT-Module: catalog@1\r\nX-MT-Internal-Token: {token}\r\n"),
        format!("X-MT-Module: scan@2\r\nX-MT-Internal-Token: {token}\r\n"),
    ] {
        let path = "/cmd/catalog.categories.create";
        let (status, reply) = request(&server.socket, "POST", path, &headers, body.clone()).await;
        assert_eq!((status, &reply["code"]), (401, &json!("unauthenticated")));
        assert!(!reply.to_string().contains(&token));
    }
}

/// D15: the caller is checked before the body, and every refusal has the same shape.
#[tokio::test(flavor = "multi_thread")]
async fn refusals_have_one_shape_and_come_before_the_body() {
    let scratch = Scratch::new("http-shape");
    let server = start(&scratch).await;
    let huge = vec![b' '; BODY_LIMIT_BYTES + 1];
    let path = "/cmd/catalog.categories.create";
    let (status, _) = request(&server.socket, "POST", path, "", huge.clone()).await;
    assert_eq!(status, 401);
    let token = root().token("catalog", 1);
    let headers = format!("X-MT-Module: catalog@1\r\nX-MT-Internal-Token: {token}\r\n");
    let (status, body) = request(&server.socket, "POST", path, &headers, huge).await;
    assert_eq!((status, &body["code"]), (413, &json!("payload_too_large")));
    for (path, bad) in [
        (path, ""),
        (path, "{"),
        (path, "[]"),
        (path, r#"{"args":{},"fence":"x"}"#),
        ("/batch", r#"{"entries":[]}"#),
    ] {
        let bad = bad.as_bytes().to_vec();
        let (status, body) = request(&server.socket, "POST", path, &headers, bad).await;
        assert_eq!((status, &body["code"]), (400, &json!("invalid_arguments")));
        assert!(body["detail"].is_string());
    }
    let (status, body) = call(
        &server,
        "catalog@1",
        "/cmd/catalog.nope",
        json!({ "args": {} }),
    )
    .await;
    assert_eq!((status, &body["code"]), (400, &json!("unknown_command")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fence_that_is_not_live_is_a_conflict() {
    let scratch = Scratch::new("http-fence");
    let server = start(&scratch).await;
    let lease = |ttl_ms: u64| json!({ "args": { "scope": "library:/m", "ttl_ms": ttl_ms } });
    let (_, granted) = call(&server, "scan@1", "/cmd/lease.acquire", lease(60_000)).await;
    let fence = granted["result"]["fence"].as_u64().unwrap();
    let item = json!({ "path": "/m/a.mkv", "media_root": "/m", "code": "a" });
    let body =
        |fence: u64| json!({ "scope": "library:/m", "fence": fence, "args": { "items": [item] } });
    let (status, _) = call(&server, "scan@1", "/cmd/scan.upsert_movies", body(fence)).await;
    assert_eq!(status, 200);
    let refused = async |fence: u64| {
        let path = "/cmd/scan.upsert_movies";
        let (status, reply) = call(&server, "scan@1", path, body(fence)).await;
        assert_eq!(status, 409, "{reply}");
        reply["code"].clone()
    };
    assert_eq!(refused(fence - 1).await, "stale_fence");
    assert_eq!(refused(fence + 1).await, "lease_not_held");
    let (_, granted) = call(&server, "scan@1", "/cmd/lease.acquire", lease(MIN_TTL_MS)).await;
    tokio::time::sleep(Duration::from_millis(MIN_TTL_MS + 50)).await;
    let fence = granted["result"]["fence"].as_u64().unwrap();
    assert_eq!(refused(fence).await, "lease_expired");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_is_answered_in_order_and_everything_is_counted() {
    let scratch = Scratch::new("http-batch");
    let server = start(&scratch).await;
    support::seed(
        &server.service,
        "INSERT INTO movies (id, path, code) VALUES (1, '/m/a.mkv', 'a')",
    );
    let tag =
        |name: &str| json!({ "name": "catalog.tags.add", "args": { "movie_id": 1, "tag": name } });
    let (status, reply) = call(&server, "catalog@1", "/batch", json!([tag("a"), tag("b")])).await;
    assert_eq!(
        (status, reply["responses"].as_array().unwrap().len()),
        (200, 2)
    );
    let remove = json!({ "args": { "movie_id": 1, "tag": "a" } });
    call(&server, "catalog@1", "/cmd/catalog.tags.remove", remove).await;
    call(&server, "catalog@1", "/cmd/catalog.nope", json!({})).await;
    let (status, text) = request(&server.socket, "GET", "/internal/metrics", "", Vec::new()).await;
    let expected = "# TYPE mediatree_storaged_commands_total counter\n\
                    mediatree_storaged_commands_total 1\n\
                    # TYPE mediatree_storaged_rejections_total counter\n\
                    mediatree_storaged_rejections_total 1\n\
                    # TYPE mediatree_storaged_batches_total counter\n\
                    mediatree_storaged_batches_total 1\n\
                    # TYPE mediatree_storaged_batch_entries_total counter\n\
                    mediatree_storaged_batch_entries_total 2\n";
    assert_eq!((status, text), (200, json!(expected)));
}

/// D17: readiness does not wait for a running write, and waiting requests are bounded.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_write_neither_hides_readiness_nor_lets_requests_pile_up() {
    let scratch = Scratch::new("http-busy");
    let server = start(&scratch).await;
    let (release, held) = std::sync::mpsc::channel::<()>();
    let service = server.service.clone();
    let writing = std::thread::spawn(move || {
        service.writer().immediate(|_| {
            let _ = held.recv();
            Ok(())
        })
    });
    let get = |path: &'static str| request(&server.socket, "GET", path, "", Vec::new());
    assert_eq!(get("/internal/ready").await.0, 200);
    assert_eq!(get("/internal/health").await.0, 200);

    let waiting: Vec<_> = (0..MAX_WAITING_REQUESTS + 4)
        .map(|index| {
            let socket = server.socket.clone();
            let token = root().token("catalog", 1);
            let headers = format!("X-MT-Module: catalog@1\r\nX-MT-Internal-Token: {token}\r\n");
            let body = json!({ "args": { "name": format!("c{index}") } })
                .to_string()
                .into_bytes();
            tokio::spawn(async move {
                request(
                    &socket,
                    "POST",
                    "/cmd/catalog.categories.create",
                    &headers,
                    body,
                )
                .await
                .0
            })
        })
        .collect();
    while waiting.iter().filter(|task| task.is_finished()).count() < 4 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    release.send(()).unwrap();
    writing.join().unwrap().unwrap();
    let mut statuses = Vec::new();
    for task in waiting {
        statuses.push(task.await.unwrap());
    }
    statuses.sort_unstable();
    let (accepted, busy) = statuses.split_at(MAX_WAITING_REQUESTS);
    assert!(accepted.iter().all(|status| *status == 200), "{statuses:?}");
    assert!(busy.iter().all(|status| *status == 503), "{statuses:?}");
    let written = support::rows(&server.service, "SELECT id FROM categories").len();
    assert_eq!(written, MAX_WAITING_REQUESTS);
}

/// A caller that hangs up used to give its place back while its command still waited, so
/// reconnecting could queue any number of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_that_hangs_up_keeps_its_place_until_its_command_ends() {
    let scratch = Scratch::new("http-hang-up");
    let server = start(&scratch).await;
    let (release, held) = std::sync::mpsc::channel::<()>();
    let service = server.service.clone();
    let writing = std::thread::spawn(move || {
        service.writer().immediate(|_| {
            let _ = held.recv();
            Ok(())
        })
    });
    let token = root().token("catalog", 1);
    let body = json!({ "args": { "name": "late" } }).to_string();
    let head = format!(
        "POST /cmd/catalog.categories.create HTTP/1.1\r\nHost: storaged\r\n\
         X-MT-Module: catalog@1\r\nX-MT-Internal-Token: {token}\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    for _ in 0..3 {
        let callers: Vec<_> = (0..MAX_WAITING_REQUESTS)
            .map(|_| {
                let mut stream = UnixStream::connect(&server.socket).unwrap();
                stream.write_all(head.as_bytes()).unwrap();
                stream
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(callers);
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let args = json!({ "args": { "name": "refused" } });
    let path = "/cmd/catalog.categories.create";
    let next = tokio::time::timeout(
        Duration::from_secs(2),
        call(&server, "catalog@1", path, args),
    );
    let (status, reply) = next.await.expect("an answer without waiting");
    assert_eq!((status, &reply["code"]), (503, &json!("busy")));
    release.send(()).unwrap();
    writing.join().unwrap().unwrap();
    let written = || support::rows(&server.service, "SELECT id FROM categories").len();
    while written() < MAX_WAITING_REQUESTS {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(written(), MAX_WAITING_REQUESTS);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_signal_finishes_the_running_request() {
    let scratch = Scratch::new("http-stop");
    let mut server = start(&scratch).await;
    let (release, held) = std::sync::mpsc::channel::<()>();
    let service = server.service.clone();
    let writing = std::thread::spawn(move || {
        service.writer().immediate(|_| {
            let _ = held.recv();
            Ok(())
        })
    });
    let body = json!({ "args": { "name": "late" } });
    let stop = server.stop.take().unwrap();
    let pending = call(&server, "catalog@1", "/cmd/catalog.categories.create", body);
    let ((status, _), ()) = tokio::join!(pending, async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        release.send(()).unwrap();
    });
    assert_eq!(status, 200);
    writing.join().unwrap().unwrap();
    server.task.await.unwrap().unwrap();
    assert_eq!(
        support::rows(&server.service, "SELECT name FROM categories"),
        [json!(["late"])]
    );
}

/// D12: only an abandoned socket may be replaced.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_socket_or_a_regular_file_is_never_removed() {
    let scratch = Scratch::new("http-socket");
    let server = start(&scratch).await;
    let state = || AppState::new(server.service.clone(), root());
    let refused = http::serve_uds(&server.socket, state(), async {})
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::AddrInUse);
    assert_eq!(
        request(&server.socket, "GET", "/internal/health", "", Vec::new())
            .await
            .0,
        200
    );

    let file = scratch.join("notes.txt");
    std::fs::write(&file, "keep").unwrap();
    http::serve_uds(&file, state(), async {}).await.unwrap_err();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");

    let abandoned = scratch.join("old.sock");
    drop(std::os::unix::net::UnixListener::bind(&abandoned).unwrap());
    http::serve_uds(&abandoned, state(), async {})
        .await
        .unwrap();
}
