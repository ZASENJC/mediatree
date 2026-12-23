//! The gateway against a host that speaks CCR-009, inside one process.
mod support;

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use gateway::routing::ModuleState;
use gateway::{AuthConfig, AuthPhase, Gateway, GatewayConfig};
use serde_json::{json, Value};
use support::host::{root_key, Disk, StubHost};
use support::{basic_header, eventually, password_hash, Harness, MockModule, Reply, TempDir};

const PASSWORD: &str = "B8MatrixPass1";
const LEGACY_PASSWORD: &str = "legacy-password";

struct Stack {
    host: StubHost,
    harness: Harness,
}

impl Stack {
    async fn start(auth_state: &'static str) -> Self {
        Self::with(auth_state, |_| {}).await
    }

    async fn configured() -> Self {
        Self::with("configured", |host| {
            host.configure(|stored| {
                stored.user = "admin".into();
                stored.hash = password_hash(PASSWORD);
            });
        })
        .await
    }

    async fn with(auth_state: &'static str, prepare: impl FnOnce(&StubHost)) -> Self {
        let dir = TempDir::new("platform");
        let host = StubHost::start(dir.path(), auth_state);
        prepare(&host);
        let mut config =
            GatewayConfig::api_only(dir.path().join("data"), root_key().token("gateway", 1));
        config.host_socket = Some(host.socket.to_str().unwrap().to_owned());
        config.environment_admin = AuthConfig {
            user: "env-admin".into(),
            password: "env-password".into(),
            ..AuthConfig::default()
        };
        let gateway = Arc::new(Gateway::starting(config));
        tokio::spawn(gateway::platform::follow_host(
            Arc::clone(&gateway),
            root_key(),
        ));
        let harness = Harness {
            router: gateway::build_router(Arc::clone(&gateway)),
            gateway,
            dir,
            modules: Default::default(),
        };
        eventually("ready", || async { harness.gateway.informed() }).await;
        Self { host, harness }
    }

    async fn post(&self, path: &str, authorization: &str, body: Value) -> (StatusCode, Value) {
        let headers = [
            ("authorization", authorization),
            ("content-type", "application/json"),
        ];
        let body = body.to_string();
        let answer = self.harness.request("POST", path, &headers, Some(&body));
        let (status, _, body) = answer.await;
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn setup(&self, username: &str) -> (StatusCode, Value) {
        let body = json!({ "username": username, "password": PASSWORD });
        self.post("/api/auth/setup", "", body).await
    }

    async fn login(&self, username: &str, password: &str) -> (StatusCode, Value) {
        let body = json!({ "username": username, "password": password });
        self.post("/api/auth/login", "", body).await
    }

    async fn change(&self, session: &str, old: &str, new: &str) -> (StatusCode, Value) {
        let body = json!({
            "old_username": "admin", "old_password": old,
            "new_username": "admin", "new_password": new,
        });
        self.post("/api/auth/change-password", session, body).await
    }

    async fn get(&self, path: &str, authorization: &str) -> StatusCode {
        let headers = [("authorization", authorization)];
        self.harness.request("GET", path, &headers, None).await.0
    }

    async fn module(&self, id: &str, generation: u64) -> MockModule {
        let name = format!("{id}-{generation}");
        MockModule::start(self.harness.dir.path(), &name, Reply::json("{}")).await
    }
}

fn session(answer: &Value) -> String {
    format!("Bearer {}", answer["token"].as_str().expect("a session"))
}

// ---- accounts ----

#[tokio::test]
async fn setup_is_on_disk_before_it_is_reported() {
    let stack = Stack::start("setup").await;
    stack.host.stored().disk = Disk::Full;
    let (status, answer) = stack.setup("admin").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        answer["detail"],
        "无法写入配置文件，账号未保存。请检查数据目录的权限和剩余空间。"
    );
    assert_eq!(stack.harness.gateway.auth().phase, AuthPhase::Setup);

    stack.host.stored().disk = Disk::Works;
    let (status, answer) = stack.setup("  admin ").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["ok"], true);
    assert_eq!(stack.host.stored().user, "admin");
    assert!(stack.host.stored().hash.starts_with("pbkdf2:"));
    assert_eq!(stack.host.stored().writes, ["setup"]);
    let session = session(&answer);
    assert_eq!(stack.get("/api/version", &session).await, StatusCode::OK);
    assert_eq!(stack.setup("other").await.0, StatusCode::CONFLICT);
    assert_eq!(stack.login("admin", PASSWORD).await.0, StatusCode::OK);
}

#[tokio::test]
async fn of_concurrent_setups_exactly_one_succeeds() {
    let stack = Stack::start("setup").await;
    let names = ["a", "b", "c", "d"];
    let attempts = names.map(|name| stack.setup(name));
    let answers = futures_util::future::join_all(attempts).await;
    let won: Vec<usize> = (0..names.len())
        .filter(|index| answers[*index].0 == StatusCode::OK)
        .collect();
    assert_eq!(won.len(), 1, "{answers:?}");
    assert_eq!(stack.host.stored().user, names[won[0]]);
    assert_eq!(stack.host.stored().writes.len(), 1);
    let lost = answers.iter().filter(|(status, _)| !status.is_success());
    for (status, answer) in lost {
        assert_eq!(*status, StatusCode::CONFLICT);
        assert_eq!(answer["detail"], "Authentication is already initialized");
    }
}

#[tokio::test]
async fn a_setup_whose_answer_was_lost_is_checked_with_the_host() {
    let stack = Stack::start("setup").await;
    stack.host.stored().disk = Disk::AnswerLost;
    let (status, answer) = stack.setup("admin").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let stack = Stack::start("setup").await;
    stack.host.stop();
    let (status, answer) = stack.setup("admin").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer["module"], "host");
    assert_eq!(stack.harness.gateway.auth().phase, AuthPhase::Setup);
}

#[tokio::test]
async fn a_password_change_is_stored_and_ends_every_old_session() {
    let stack = Stack::configured().await;
    let old = session(&stack.login("admin", PASSWORD).await.1);
    let new_password = "another-password";

    assert_eq!(
        stack.change("", PASSWORD, new_password).await,
        (
            StatusCode::UNAUTHORIZED,
            json!({ "detail": "Unauthorized" })
        )
    );
    assert_eq!(
        stack.change(&old, "wrong-password", new_password).await,
        (
            StatusCode::UNAUTHORIZED,
            json!({ "detail": "Invalid credentials" })
        )
    );
    stack.host.stored().disk = Disk::Full;
    let refused = stack.change(&old, PASSWORD, new_password).await;
    assert_eq!(refused.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(stack.login("admin", PASSWORD).await.0, StatusCode::OK);

    // An unrelated setting was saved meanwhile, so the known revision is out of date.
    stack.host.stored().disk = Disk::Works;
    stack.host.stored().revision += 5;
    let changed = stack.change(&old, PASSWORD, new_password).await;
    assert_eq!(changed, (StatusCode::OK, json!({ "ok": true })));
    assert_eq!(stack.host.stored().writes, ["change"]);
    assert_eq!(
        stack.get("/api/config", &old).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        stack.login("admin", PASSWORD).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(stack.login("admin", new_password).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_legacy_hash_is_upgraded_and_a_failed_write_does_not_stop_the_login() {
    for disk in [Disk::Full, Disk::Works] {
        let stack = Stack::with("configured", |host| {
            host.configure(|stored| {
                stored.user = "admin".into();
                stored.hash = mt_auth::legacy_sha256(LEGACY_PASSWORD);
                stored.disk = disk;
            });
        })
        .await;
        let logins = [(), ()].map(|()| stack.login("admin", LEGACY_PASSWORD));
        for (status, answer) in futures_util::future::join_all(logins).await {
            assert_eq!(status, StatusCode::OK, "{answer}");
            let session = session(&answer);
            assert_eq!(stack.get("/api/config", &session).await, StatusCode::OK);
        }
        let upgraded = stack.host.stored().hash.starts_with("pbkdf2:");
        assert_eq!(upgraded, disk == Disk::Works);
        assert!(stack.host.stored().writes.len() <= 1);
    }
}

#[tokio::test]
async fn a_lost_or_unreadable_account_never_reopens_setup() {
    for (state, code, parts) in [
        (
            "lost",
            Some("admin_lost"),
            vec!["config.json", "docker exec <容器> mt-host reset-admin"],
        ),
        (
            "locked",
            None,
            vec![
                "配置文件 config.json 无法读取，已锁定登录与初始化。请在服务器上从备份恢复该文件后重启。",
            ],
        ),
    ] {
        let stack = Stack::start(state).await;
        for (status, answer) in [
            stack.setup("admin").await,
            stack.login("admin", PASSWORD).await,
        ] {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(answer.get("code").and_then(Value::as_str), code);
            for part in &parts {
                assert!(answer["detail"].as_str().unwrap().contains(part));
            }
        }
        assert!(stack.host.stored().writes.is_empty());
        let basic = basic_header("admin", PASSWORD);
        assert_eq!(
            stack.get("/api/config", &basic).await,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn a_preconfigured_administrator_can_log_in_and_change_the_password() {
    let stack = Stack::start("env").await;
    assert_eq!(stack.setup("admin").await.0, StatusCode::CONFLICT);
    let (status, answer) = stack.login("env-admin", "env-password").await;
    assert_eq!(status, StatusCode::OK);
    let body = json!({
        "old_username": "env-admin", "old_password": "env-password",
        "new_username": "admin", "new_password": PASSWORD,
    });
    let session = session(&answer);
    let changed = stack
        .post("/api/auth/change-password", &session, body)
        .await;
    assert_eq!(changed.0, StatusCode::OK);
    assert_eq!(stack.login("admin", PASSWORD).await.0, StatusCode::OK);
    assert_eq!(
        stack.login("env-admin", "env-password").await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_restored_configuration_replaces_the_credentials_in_memory() {
    let stack = Stack::configured().await;
    let old = session(&stack.login("admin", PASSWORD).await.1);
    // Saving an unrelated setting leaves sessions alone.
    stack.host.configure(|_| {});
    eventually("the event is committed", || async {
        stack.host.stored().committed >= 2
    })
    .await;
    assert_eq!(stack.get("/api/config", &old).await, StatusCode::OK);

    stack.host.configure(|stored| {
        stored.user = "restored".into();
        stored.hash = password_hash("restored-password");
    });
    eventually("the old session ends", || async {
        stack.get("/api/config", &old).await == StatusCode::UNAUTHORIZED
    })
    .await;
    assert_eq!(
        stack.login("restored", "restored-password").await.0,
        StatusCode::OK
    );
}

// ---- modules ----

#[tokio::test]
async fn module_changes_reach_requests_within_a_second() {
    let stack = Stack::configured().await;
    let session = session(&stack.login("admin", PASSWORD).await.1);
    assert_eq!(
        stack.get("/api/folders", &session).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let first = stack.module("catalog", 1).await;
    let second = stack.module("catalog", 2).await;
    for (generation, state, module, expected) in [
        (1, "ready", &first, StatusCode::OK),
        (1, "crashloop", &first, StatusCode::SERVICE_UNAVAILABLE),
        (2, "starting", &second, StatusCode::SERVICE_UNAVAILABLE),
        (2, "ready", &second, StatusCode::OK),
        (2, "disabled", &second, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        stack
            .host
            .publish("catalog", generation, state, &module.socket);
        let changed = eventually(state, || async {
            stack.get("/api/folders", &session).await == expected
        });
        tokio::time::timeout(Duration::from_secs(1), changed)
            .await
            .expect("within one second");
    }
    // Each generation was called with its own token and nothing that identifies the gateway.
    for (generation, module) in [(1, &first), (2, &second)] {
        for request in module.requests().await {
            assert_eq!(
                request.header_all("x-mt-internal-token"),
                [root_key().token("catalog", generation)]
            );
            assert_eq!(request.header("x-mt-gen"), Some(&*generation.to_string()));
            assert_eq!(request.header("x-mt-auth"), Some("app"));
            assert_eq!(request.header("x-mt-module"), None);
            assert_eq!(request.header("authorization"), None);
        }
    }
}

#[tokio::test]
async fn an_absent_host_leaves_the_last_table_in_force() {
    let stack = Stack::configured().await;
    let session = session(&stack.login("admin", PASSWORD).await.1);
    let catalog = stack.module("catalog", 1).await;
    stack.host.publish("catalog", 1, "ready", &catalog.socket);
    eventually("published", || async {
        stack.get("/api/folders", &session).await == StatusCode::OK
    })
    .await;
    stack.host.stop();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(stack.get("/api/folders", &session).await, StatusCode::OK);
    assert_eq!(
        stack.get("/api/version", &session).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    stack.host.listen();
    stack
        .host
        .publish("catalog", 1, "draining", &catalog.socket);
    eventually("the restarted host is followed", || async {
        let routes = stack.harness.gateway.routes();
        routes.module("catalog").unwrap().state == ModuleState::Draining
    })
    .await;
    assert_eq!(stack.get("/api/version", &session).await, StatusCode::OK);
}

#[tokio::test]
async fn the_hosts_own_routes_are_forwarded_with_the_gateways_identity() {
    let stack = Stack::configured().await;
    let session = session(&stack.login("admin", PASSWORD).await.1);
    for (method, path, level) in [
        ("GET", "/api/version", "public"),
        ("GET", "/api/config", "app"),
        ("POST", "/api/config", "app"),
        ("GET", "/api/modules", "app"),
        ("POST", "/api/modules/catalog/restart", "app"),
        ("GET", "/api/capabilities", "app"),
        ("GET", "/api/tasks?active=1", "app"),
        ("POST", "/api/tasks/01J/cancel", "app"),
    ] {
        let headers = [("authorization", session.as_str())];
        let answer = stack.harness.request(method, path, &headers, None);
        let (status, _, body) = answer.await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, json!({ "target": path, "auth": level }));
    }
    assert_eq!(stack.host.stored().rejected, 0);
    assert_eq!(
        stack.get("/api/tasks", "").await,
        StatusCode::UNAUTHORIZED,
        "the native routes need a session"
    );
}

#[tokio::test]
async fn the_event_stream_arrives_unbuffered_and_ends_with_the_gateway() {
    use http_body_util::BodyExt;
    let stack = Stack::configured().await;
    let request = axum::http::Request::get("/api/events")
        .header("authorization", basic_header("admin", PASSWORD))
        .header("accept-encoding", "gzip")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = stack.harness.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key("content-encoding"));
    let mut body = response.into_body();
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame());
    let first = first.await.expect("not buffered").unwrap().unwrap();
    assert_eq!(first.into_data().unwrap(), "{\"type\":\"hello\"}\n");
    stack.harness.gateway.begin_shutdown();
    let end = tokio::time::timeout(Duration::from_secs(2), body.frame());
    assert!(end.await.expect("ends at shutdown").is_none());
}

/// The next piece of a stream, `None` at its end.
async fn piece(body: &mut axum::body::Body) -> Option<Vec<u8>> {
    use http_body_util::BodyExt;
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame()).await;
    let data = frame.expect("a piece or the end in time")?.unwrap();
    Some(data.into_data().unwrap().to_vec())
}

async fn still_open(body: &mut axum::body::Body) -> bool {
    let next = tokio::time::timeout(Duration::from_millis(200), piece(body));
    next.await.is_err()
}

#[tokio::test]
async fn changed_credentials_end_event_streams_but_not_playback() {
    const NEXT: &str = "AnotherPass99";
    let stack = Stack::configured().await;
    // The module has more to send but takes its time.
    let mut film = Reply::bytes(200, "video/mp4", &[0; 100]);
    film.chunks = vec![vec![0; 10]];
    film.hold_open_ms = 60_000;
    let playback = MockModule::start(stack.harness.dir.path(), "playback", film).await;
    stack.host.publish("playback", 1, "ready", &playback.socket);
    let harness = &stack.harness;
    let open = |path: &'static str, authorization: String| {
        let request = axum::http::Request::get(path)
            .header("authorization", authorization)
            .body(axum::body::Body::empty());
        async move {
            let response = harness.send(request.unwrap()).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            let mut body = response.into_body();
            assert!(piece(&mut body).await.is_some());
            body
        }
    };
    let (_, first) = stack.login("admin", PASSWORD).await;
    let (_, second) = stack.login("admin", PASSWORD).await;
    let mut events = [
        open("/api/events", session(&first)).await,
        open("/api/events", session(&second)).await,
        open("/api/events", basic_header("admin", PASSWORD)).await,
    ];
    let mut film = open("/api/stream/5", session(&second)).await;
    // Another setting changes the revision and concerns nobody's session.
    stack.host.configure(|_| ());
    for body in &mut events {
        assert!(still_open(body).await);
    }
    let (status, _) = stack.change(&session(&first), PASSWORD, NEXT).await;
    assert_eq!(status, StatusCode::OK);
    for body in &mut events {
        assert!(piece(body).await.is_none(), "ended by the change");
    }

    let (_, third) = stack.login("admin", NEXT).await;
    let mut after = open("/api/events", session(&third)).await;
    stack.host.configure(|stored| stored.auth_state = "lost");
    assert!(piece(&mut after).await.is_none(), "ended with the account");
    assert!(still_open(&mut film).await);
}

// ---- before and without the host ----

#[tokio::test]
async fn pages_load_and_the_api_names_the_missing_host_before_it_answers() {
    let dir = TempDir::new("no-host");
    dir.write("dist/index.html", b"<html>app</html>");
    dir.write("dist/assets/app.js", b"js");
    let mut config = GatewayConfig::api_only(dir.path().join("data"), "own");
    config.dist_dir = Some(dir.path().join("dist"));
    config.host_socket = Some(dir.path().join("absent.sock").display().to_string());
    let gateway = Arc::new(Gateway::starting(config));
    let harness = Harness {
        router: gateway::build_router(Arc::clone(&gateway)),
        gateway,
        dir,
        modules: Default::default(),
    };
    for path in ["/", "/settings/deep", "/assets/app.js"] {
        assert_eq!(harness.get(path).await.0, StatusCode::OK, "{path}");
    }
    let body = r#"{"username":"admin","password":"long enough"}"#;
    for (method, path, body) in [
        ("GET", "/api/auth/status", None),
        ("GET", "/api/version", None),
        ("GET", "/api/folders", None),
        ("POST", "/api/auth/login", Some(body)),
        ("POST", "/api/auth/setup", Some(body)),
    ] {
        let headers = [("content-type", "application/json")];
        let (status, _, body) = harness.request(method, path, &headers, body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "module_unavailable");
        assert_eq!(body["module"], "host");
    }
}

#[tokio::test]
async fn internal_probes_need_the_token_and_are_not_public() {
    use tower::ServiceExt;
    let stack = Stack::configured().await;
    let basic = basic_header("admin", PASSWORD);
    for path in ["/internal/health", "/internal/ready", "/internal/routes"] {
        assert_eq!(stack.get(path, "").await, StatusCode::UNAUTHORIZED);
        assert_eq!(stack.get(path, &basic).await, StatusCode::NOT_FOUND);
    }
    let internal = |gateway: &Arc<Gateway>, path: &str, token: &str| {
        let router = gateway::platform::internal_router(Arc::clone(gateway));
        let request = axum::http::Request::get(path)
            .header("x-mt-internal-token", token)
            .body(axum::body::Body::empty())
            .unwrap();
        async move { router.oneshot(request).await.unwrap().status() }
    };
    let own = root_key().token("gateway", 1);
    let gateway = &stack.harness.gateway;
    assert_eq!(internal(gateway, "/internal/ready", &own).await, 503);
    gateway.set_ready();
    assert_eq!(internal(gateway, "/internal/ready", &own).await, 200);
    assert_eq!(internal(gateway, "/internal/ready", "guess").await, 401);
    let waiting = Arc::new(Gateway::starting(GatewayConfig::api_only("/tmp", "own")));
    assert_eq!(internal(&waiting, "/internal/health", "own").await, 200);
}
