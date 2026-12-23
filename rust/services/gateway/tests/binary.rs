//! The shipped binary over real TCP, behind a stub host.
mod support;

use std::time::{Duration, Instant};

use serde_json::json;
use support::binary::Binary;
use support::host::{root_key, StubHost};
use support::{basic_header, call, eventually, password_hash, MockModule, Reply, TempDir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PASSWORD: &str = "correct horse battery";

struct Stack {
    dir: TempDir,
    host: StubHost,
    binary: Binary,
}

impl Stack {
    async fn start(auth_state: &'static str, extra: &[(&str, &str)]) -> Self {
        let dir = TempDir::new("binary");
        let host = StubHost::start(dir.path(), auth_state);
        if auth_state == "configured" {
            host.configure(|stored| {
                stored.user = "admin".into();
                stored.hash = password_hash(PASSWORD);
            });
        }
        let binary = Binary::start(dir.path(), &host, extra).await;
        binary.ready(dir.path()).await;
        Self { dir, host, binary }
    }

    async fn module(&self, id: &str, generation: u64, reply: Reply) -> MockModule {
        let module = MockModule::start(self.dir.path(), id, reply).await;
        self.host.publish(id, generation, "ready", &module.socket);
        module
    }

    async fn get(&self, path: &str, authorization: &str) -> support::Answer {
        let headers = [("authorization", authorization)];
        call(self.binary.port, "GET", path, &headers, "").await
    }

    async fn login(&self, password: &str, forwarded_for: &str) -> support::Answer {
        let headers = [("x-forwarded-for", forwarded_for)];
        let body = json!({ "username": "admin", "password": password }).to_string();
        call(self.binary.port, "POST", "/api/auth/login", &headers, &body).await
    }

    async fn wait_for(&self, path: &str, authorization: &str, status: u16) {
        eventually(path, || async {
            self.get(path, authorization).await.status == status
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn from_first_start_to_a_module_that_goes_away_and_returns() {
    let stack = Stack::start("setup", &[]).await;
    let port = stack.binary.port;
    let status = call(port, "GET", "/api/auth/status", &[], "").await;
    assert_eq!(status.json()["auth_configured"], false);

    let account = json!({ "username": "admin", "password": PASSWORD }).to_string();
    let created = call(port, "POST", "/api/auth/setup", &[], &account).await;
    assert_eq!(created.status, 200);
    assert_eq!(stack.host.stored().user, "admin");
    let login = call(port, "POST", "/api/auth/login", &[], &account).await;
    assert_eq!(login.status, 200);
    let token = login.json()["token"].as_str().unwrap().to_owned();
    let session = format!("Bearer {token}");

    assert_eq!(stack.get("/api/folders", &session).await.status, 503);
    let catalog = stack.module("catalog", 1, Reply::json("[1]")).await;
    stack.wait_for("/api/folders", &session, 200).await;
    assert_eq!(stack.get("/api/folders", &session).await.body, b"[1]");
    let request = catalog.last().await;
    assert_eq!(
        request.header("x-mt-internal-token"),
        Some(root_key().token("catalog", 1).as_str())
    );
    assert_eq!(request.header("x-forwarded-for"), Some("127.0.0.1"));
    assert_eq!(request.header("x-forwarded-port"), Some(&*port.to_string()));

    let changed = Instant::now();
    let socket = &catalog.socket;
    stack.host.publish("catalog", 1, "crashloop", socket);
    stack.wait_for("/api/folders", &session, 503).await;
    assert!(changed.elapsed() < Duration::from_secs(1));
    let offline = stack.get("/api/folders", &session).await.json();
    assert_eq!(
        offline,
        json!({ "detail": "模块暂不可用", "code": "module_unavailable", "module": "catalog" })
    );
    let changed = Instant::now();
    stack.host.publish("catalog", 2, "ready", socket);
    stack.wait_for("/api/folders", &session, 200).await;
    assert!(changed.elapsed() < Duration::from_secs(1));

    let hash = stack.host.stored().hash.clone();
    let log = stack.binary.log.lock().unwrap().clone();
    assert!(log.contains("gateway started"), "{log}");
    for secret in [
        PASSWORD,
        &token,
        &hash,
        &support::host::root_hex(),
        &root_key().token("gateway", 1),
        &root_key().token("catalog", 1),
    ] {
        assert!(!log.contains(secret), "a secret is in the log");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_finishes_open_downloads_and_refuses_new_connections() {
    let mut stack = Stack::start("configured", &[]).await;
    let basic = basic_header("admin", PASSWORD);
    let mut reply = Reply::bytes(206, "video/mp4", &[]);
    reply.headers = vec![
        ("content-type".into(), "video/mp4".into()),
        ("content-range".into(), "bytes 0-99999/200000".into()),
        ("content-length".into(), "100000".into()),
    ];
    reply.chunks = vec![vec![7; 1000]; 100];
    let playback = stack.module("playback", 1, reply).await;
    stack.wait_for("/api/stream/5", &basic, 206).await;

    let port = stack.binary.port;
    let open = |path: &'static str| {
        let request = format!(
            "GET {path} HTTP/1.1\r\nhost: x\r\nauthorization: {basic}\r\nrange: bytes=0-99999\r\n\
             connection: close\r\n\r\n"
        );
        async move {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut first = vec![0; 256];
            let read = stream.read(&mut first).await.unwrap();
            first.truncate(read);
            (stream, first)
        }
    };
    let (mut events, _) = open("/api/events").await;
    let (mut download, mut wire) = open("/api/stream/5").await;
    stack.binary.terminate();
    eventually("the port is closed", || async {
        TcpStream::connect(("127.0.0.1", port)).await.is_err()
    })
    .await;
    download.read_to_end(&mut wire).await.unwrap();
    let answer = support::Answer::parse(&wire);
    assert_eq!(answer.status, 206);
    assert_eq!(answer.body, vec![7; 100_000]);
    events.read_to_end(&mut Vec::new()).await.unwrap();

    let exit = tokio::time::timeout(Duration::from_secs(5), stack.binary.child.wait());
    assert!(exit
        .await
        .expect("exits after the drain")
        .unwrap()
        .success());
    assert!(!stack.dir.path().join("gateway/1.sock").exists());
    assert_eq!(playback.last().await.header("range"), Some("bytes=0-99999"));
}

/// The host kills the gateway after six seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_download_that_does_not_end_is_cut_off_in_time() {
    let mut stack = Stack::start("configured", &[]).await;
    let basic = basic_header("admin", PASSWORD);
    let mut endless = Reply::bytes(200, "video/mp4", &[7; 1000]);
    endless.headers = vec![("content-length".into(), "100000".into())];
    endless.hold_open_ms = 60_000;
    stack.module("playback", 1, endless).await;
    // Published last, so the table that has this one has both.
    stack.module("catalog", 1, Reply::json("[]")).await;
    stack.wait_for("/api/folders", &basic, 200).await;

    let mut player = TcpStream::connect(("127.0.0.1", stack.binary.port))
        .await
        .unwrap();
    let request =
        format!("GET /api/stream/5 HTTP/1.1\r\nhost: x\r\nauthorization: {basic}\r\n\r\n");
    player.write_all(request.as_bytes()).await.unwrap();
    assert!(player.read(&mut [0; 256]).await.unwrap() > 0);
    let stopped = Instant::now();
    stack.binary.terminate();
    let exit = tokio::time::timeout(Duration::from_secs(6), stack.binary.child.wait());
    assert!(exit.await.expect("exits in time").unwrap().success());
    assert!(stopped.elapsed() > Duration::from_secs(4), "it had time");
}

/// DIFF-096
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_failed_logins_have_to_wait() {
    let stack = Stack::start("configured", &[]).await;
    for attempt in 0..5 {
        // Without a configured proxy the header is just a claim and changes nothing.
        let from = format!("198.51.100.{attempt}");
        assert_eq!(stack.login("wrong password", &from).await.status, 401);
    }
    let refused = stack.login(PASSWORD, "198.51.100.99").await;
    assert_eq!(refused.status, 429);
    assert_eq!(refused.header("retry-after"), Some("1"));
    assert_eq!(
        refused.json(),
        json!({ "detail": "登录失败次数过多，请在 1 秒后重试。", "code": "too_many_attempts" })
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(stack.login(PASSWORD, "").await.status, 200);
    assert_eq!(stack.login("wrong password", "").await.status, 401);
    let log = stack.binary.log.lock().unwrap().clone();
    assert_eq!(log.matches("TRUSTED_PROXIES=127.0.0.1").count(), 1, "{log}");
}

/// DIFF-096
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_logins_never_affect_somebody_who_is_signed_in() {
    let stack = Stack::start("configured", &[]).await;
    stack
        .module("playback", 1, Reply::bytes(200, "video/mp4", b"x"))
        .await;
    let port = stack.binary.port;
    let token = |answer: support::Answer| answer.json()["token"].as_str().unwrap().to_owned();
    let session = format!("Bearer {}", token(stack.login(PASSWORD, "").await));
    let signed_in = [("authorization", session.as_str())];
    let media = call(port, "POST", "/api/media-token", &signed_in, "").await;
    let stream = format!("/api/stream/5?token={}", token(media));
    stack.wait_for(&stream, "", 200).await;

    // Everybody shares one address here, like behind a proxy that was not configured.
    // Two failures beyond the fifth make the wait long enough for the checks below.
    for pause in [0, 0, 0, 0, 0, 1100, 2100] {
        tokio::time::sleep(Duration::from_millis(pause)).await;
        assert_eq!(stack.login("wrong password", "").await.status, 401);
    }
    let change = json!({
        "old_username": "admin", "old_password": PASSWORD,
        "new_username": "admin", "new_password": "another password",
    });
    for (method, path, body) in [
        ("GET", "/api/config", String::new()),
        ("GET", stream.as_str(), String::new()),
        ("POST", "/api/media-token", String::new()),
        ("POST", "/api/auth/change-password", change.to_string()),
    ] {
        assert_eq!(stack.login(PASSWORD, "").await.status, 429, "still blocked");
        let answer = call(port, method, path, &signed_in, &body).await;
        assert_eq!(answer.status, 200, "{path}");
    }
}

/// Hanging up must neither hide the failures nor leave password hashes piling up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logins_that_do_not_wait_for_the_answer_are_counted_too() {
    let stack = Stack::start("configured", &[]).await;
    let pid = stack.binary.child.id().unwrap();
    let threads = || {
        std::fs::read_dir(format!("/proc/{pid}/task"))
            .unwrap()
            .count()
    };
    let idle = threads();
    let mut most = 0;
    for guess in 0..60 {
        let body = json!({ "username": "admin", "password": format!("guess {guess}") }).to_string();
        let request = format!(
            "POST /api/auth/login HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\n\
             content-length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut client = TcpStream::connect(("127.0.0.1", stack.binary.port))
            .await
            .unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        drop(client);
        most = most.max(threads());
    }
    assert!(most <= idle + 8, "{idle} threads grew to {most}");
    // At least five were counted: either the address still has to wait, or one more failure
    // makes it wait again.
    let next = stack.login("one more guess", "").await.status;
    if next != 429 {
        assert_eq!(stack.login(PASSWORD, "").await.status, 429);
    }
}

/// DIFF-096
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logins_and_basic_credentials_share_one_count() {
    let stack = Stack::start("configured", &[]).await;
    for attempt in 0..3 {
        let wrong = stack.login(&format!("wrong password {attempt}"), "").await;
        assert_eq!(wrong.status, 401);
    }
    for attempt in 0..2 {
        let wrong = basic_header("admin", &format!("wrong again {attempt}"));
        assert_eq!(stack.get("/api/config", &wrong).await.status, 401);
    }
    assert_eq!(stack.login(PASSWORD, "").await.status, 429);
    let right = basic_header("admin", PASSWORD);
    let refused = stack.get("/api/config", &right).await;
    assert_eq!(refused.status, 429);
    assert_eq!(refused.header("retry-after"), Some("1"));
}

/// DIFF-096
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_attempts_are_limited_too() {
    let stack = Stack::start("setup", &[]).await;
    let port = stack.binary.port;
    let weak = r#"{"username":"admin","password":"short"}"#;
    for _ in 0..5 {
        let answer = call(port, "POST", "/api/auth/setup", &[], weak).await;
        assert_eq!(answer.status, 400);
    }
    let answer = call(port, "POST", "/api/auth/setup", &[], weak).await;
    assert_eq!(answer.status, 429);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn behind_a_trusted_proxy_each_client_counts_for_itself() {
    let stack = Stack::start("configured", &[("TRUSTED_PROXIES", "127.0.0.1")]).await;
    for _ in 0..5 {
        let answer = stack.login("wrong password", "203.0.113.5").await;
        assert_eq!(answer.status, 401);
    }
    assert_eq!(stack.login(PASSWORD, "203.0.113.5").await.status, 429);
    assert_eq!(stack.login(PASSWORD, "203.0.113.6").await.status, 200);
    let log = stack.binary.log.lock().unwrap().clone();
    assert!(!log.contains("TRUSTED_PROXIES"), "{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_player_with_the_right_password_is_never_slowed_down() {
    let stack = Stack::start("configured", &[]).await;
    let playback = stack
        .module("playback", 1, Reply::bytes(200, "video/mp4", b"x"))
        .await;
    let basic = basic_header("admin", PASSWORD);
    stack.wait_for("/api/stream/5", &basic, 200).await;

    // Somebody else behind the same address guesses until it is blocked.
    for attempt in 0..6 {
        stack.login(&format!("wrong password {attempt}"), "").await;
    }
    assert_eq!(stack.login(PASSWORD, "").await.status, 429);
    let started = Instant::now();
    for _ in 0..60 {
        assert_eq!(stack.get("/api/stream/5", &basic).await.status, 200);
    }
    // One PBKDF2 run takes tens of milliseconds even in a release build.
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(playback.requests().await.len() > 60);

    // A wrong password in a player is refused, and is not remembered as a right one.
    let wrong = basic_header("admin", "wrong password 0");
    assert_ne!(stack.get("/api/stream/5", &wrong).await.status, 200);
}

/// A free port, so that a test can knock before the gateway has announced it.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_port_opens_when_the_host_has_answered() {
    let dir = TempDir::new("late-host");
    let host = StubHost::start(dir.path(), "configured");
    host.configure(|stored| {
        stored.user = "admin".into();
        stored.hash = password_hash(PASSWORD);
    });
    host.stop();
    let port = free_port();
    let listen = format!("127.0.0.1:{port}");
    let own = dir.path().join("gateway/1.sock");
    let token = root_key().token("gateway", 1);
    let waiting = async {
        eventually("the process runs", || async {
            support::probe(&own, "/internal/health", &token).await == Some(200)
        })
        .await;
        for _ in 0..5 {
            assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
            let ready = support::probe(&own, "/internal/ready", &token).await;
            assert_eq!(ready, Some(503));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        host.listen();
    };
    let extra = [("MT_LISTEN", listen.as_str())];
    let (binary, ()) = tokio::join!(Binary::start(dir.path(), &host, &extra), waiting);
    // The very first request finds everything in place.
    let signed_in = [("authorization", basic_header("admin", PASSWORD))];
    let signed_in = signed_in
        .each_ref()
        .map(|(name, value)| (*name, value.as_str()));
    let answer = call(binary.port, "GET", "/api/config", &signed_in, "").await;
    assert_eq!(answer.status, 200);
    let ready = support::probe(&own, "/internal/ready", &token).await;
    assert_eq!(ready, Some(200));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_124_without_the_host_the_port_opens_late_and_health_fails_until_it_answers() {
    let dir = TempDir::new("no-host");
    let storaged = MockModule::start(dir.path(), "storaged", Reply::json("{}")).await;
    let host = StubHost::start(dir.path(), "setup");
    host.stop();
    let extra = [("MT_STORAGED_SOCKET", storaged.socket.to_str().unwrap())];
    let started = Instant::now();
    let binary = Binary::start(dir.path(), &host, &extra).await;
    assert!(started.elapsed() > Duration::from_secs(9));
    binary.ready(dir.path()).await;
    let get = |path: &'static str| call(binary.port, "GET", path, &[], "");
    assert_eq!(get("/api/auth/status").await.status, 503);
    let health = get("/api/health").await;
    assert_eq!(health.status, 503);
    let checks = json!({ "database": true, "data_dir_writable": true });
    assert_eq!(
        health.json(),
        json!({ "status": "error", "checks": checks, "detail": "服务尚未就绪" })
    );
    let log = binary.log.lock().unwrap().clone();
    assert!(log.contains("先开放端口"), "{log}");

    host.listen();
    eventually("the gateway is healthy", || async {
        get("/api/health").await.status == 200
    })
    .await;
    assert_eq!(get("/api/auth/status").await.status, 200);

    // What the host said once stays in force while it is away.
    host.stop();
    eventually("the gateway has noticed", || async {
        let log = binary.log.lock().unwrap();
        log.matches("no route updates from the host").count() == 2
    })
    .await;
    let health = get("/api/health").await;
    assert_eq!(health.status, 200);
    assert_eq!(health.json(), json!({ "status": "ok", "checks": checks }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waiting_for_the_host_delays_neither_a_port_conflict_nor_a_stop() {
    let dir = TempDir::new("waiting");
    let host = StubHost::start(dir.path(), "setup");
    host.stop();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = taken.local_addr().unwrap().to_string();
    let mut conflict = Binary::command(dir.path(), &host, &[("MT_LISTEN", &taken)]);
    let output = tokio::time::timeout(Duration::from_secs(5), conflict.output());
    let output = output.await.expect("fails at once").unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(&format!("无法监听 {taken}")), "{error}");

    let child = Binary::command(dir.path(), &host, &[]).spawn().unwrap();
    let mut waiting = Binary {
        child,
        port: 0,
        log: Default::default(),
    };
    let own = dir.path().join("gateway/1.sock");
    let token = root_key().token("gateway", 1);
    eventually("the process runs", || async {
        support::probe(&own, "/internal/health", &token).await == Some(200)
    })
    .await;
    waiting.terminate();
    let exit = tokio::time::timeout(Duration::from_secs(4), waiting.child.wait());
    assert!(exit.await.expect("stops at once").unwrap().success());
}

#[tokio::test]
async fn without_an_identity_the_binary_refuses_to_start() {
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_mt-gateway"))
        .env_clear()
        .env("MT_INTERNAL_TOKEN", "own-token")
        .output()
        .await
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("MT_INTERNAL_ROOT"), "{error}");
    assert!(!error.contains("own-token"));
}
