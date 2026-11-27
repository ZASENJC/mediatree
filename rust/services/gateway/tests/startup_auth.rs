//! Exercise the shipped binary with isolated credentials, a temporary data root and UDS only.
mod support;

use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};
use support::{MockModule, Reply, TempDir, INTERNAL_TOKEN};
use tokio::time::{sleep, timeout};

const FORM: &str = r#"{"username":"operator","password":"fixture-pass"}"#;
const EMPTY: &str = r#"{"auth_user":"","auth_password_hash":""}"#;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_some() {
            return;
        }
        // Let the binary drain and flush its coverage profile on a normal shutdown.
        let _ = Command::new("kill")
            .args(["-TERM", &self.0.id().to_string()])
            .status();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start(
    dir: &Path,
    env: &[(&str, &str)],
    host: Option<&Path>,
) -> Option<(Process, mt_ipc::InternalClient)> {
    let native: Vec<_> = env
        .iter()
        .map(|(key, value)| (*key, OsStr::new(value)))
        .collect();
    start_native(dir, &native, host).await
}

async fn start_native(
    dir: &Path,
    env: &[(&str, &OsStr)],
    host: Option<&Path>,
) -> Option<(Process, mt_ipc::InternalClient)> {
    let socket = dir.join("gateway.sock");
    let mut command = Command::new(env!("CARGO_BIN_EXE_mt-gateway"));
    command
        .current_dir(dir)
        .env_clear()
        .env("MT_DATA_DIR", dir)
        .env("MT_SOCKET", &socket)
        .env("MT_INTERNAL_TOKEN", INTERNAL_TOKEN)
        .env("MT_LISTEN", "")
        .envs(env.iter().copied())
        .stdout(Stdio::null());
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    if let Some(path) = host {
        command.env("MT_HOST_SOCKET", path);
    }
    let mut process = Process(command.spawn().unwrap());
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = process.0.try_wait().unwrap() {
                assert!(!status.success());
                assert!(!socket.exists(), "startup refusal must precede bind");
                return None;
            }
            if socket.exists() {
                return Some((
                    process,
                    mt_ipc::InternalClient::from_path(&socket, "").unwrap(),
                ));
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("gateway startup completed")
}

#[tokio::test]
async fn missing_file_allows_a_complete_environment_admin_to_log_in() {
    let dir = TempDir::new("environment");
    let (_process, client) = start(
        dir.path(),
        &[("AUTH_USER", "operator"), ("AUTH_PASS", "fixture-pass")],
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        client.get("/api/auth/status").unwrap().body,
        br#"{"need_auth":true,"auth_configured":true}"#
    );
    let login = client.post("/api/auth/login", FORM).unwrap();
    assert_eq!(login.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&login.body).unwrap()["ok"],
        true
    );
    let setup = client.post("/api/auth/setup", FORM).unwrap();
    assert_eq!(setup.status, 409);
    assert_eq!(
        setup.body,
        br#"{"detail":"Authentication is already initialized"}"#
    );
}

#[tokio::test]
async fn existing_empty_config_cannot_reactivate_environment_credentials() {
    let env = [("AUTH_USER", "operator"), ("AUTH_PASS", "fixture-pass")];
    for disk in ["{}", EMPTY] {
        let dir = TempDir::new("empty-file");
        dir.write("config.json", disk.as_bytes());
        assert!(start(dir.path(), &env, None).await.is_none());
        for (user, hash, pending) in [
            ("", "", false),
            ("", "", true),
            ("saved", "prior-hash", false),
        ] {
            let snapshot = json!({"version":1,"first_setup_pending":pending,
                "config":{"auth_user":user,"auth_password_hash":hash}});
            let host =
                MockModule::start(dir.path(), "host", Reply::json(&snapshot.to_string())).await;
            assert!(start(dir.path(), &env, Some(&host.socket)).await.is_none());
        }
    }
}

#[tokio::test]
async fn a_saved_environment_username_without_trusted_migration_requires_recovery() {
    let dir = TempDir::new("legacy");
    // Frozen Settings.save_config writes these ten keys even when the password comes from env.
    let saved = json!({"javdb_base_url":"", "tmdb_access_token":"",
        "scrape_concurrency_per_library":1, "scrape_global_concurrency":1,
        "scraper_api_concurrency":1, "scraper_http_timeout":10.0,
        "update_check_enabled":true, "update_check_interval_hours":24,
        "auth_user":"operator", "auth_password_hash":""});
    dir.write("config.json", &serde_json::to_vec(&saved).unwrap());
    let env = [("AUTH_USER", "operator"), ("AUTH_PASS", "fixture-pass")];
    let old_host = json!({"version":1,"config":saved});
    let mut with_flag = old_host.clone();
    with_flag["first_setup_pending"] = json!(false);
    let mut looks_positive = with_flag.clone();
    looks_positive["verified"] = json!(true);
    looks_positive["auth_revision"] = json!(42);
    for snapshot in [old_host, with_flag, looks_positive] {
        let host = MockModule::start(dir.path(), "host", Reply::json(&snapshot.to_string())).await;
        assert!(start(dir.path(), &env, Some(&host.socket)).await.is_none());
        assert!(
            host.requests().await.is_empty(),
            "the shared-token socket must never receive the candidate"
        );
    }
}

#[tokio::test]
async fn saved_hash_and_user_take_precedence_over_environment() {
    let dir = TempDir::new("saved");
    let document = json!({"auth_user":"operator", "auth_password_hash":support::password_hash("fixture-pass")});
    dir.write("config.json", &serde_json::to_vec(&document).unwrap());
    let (_process, client) = start_native(
        dir.path(),
        &[
            ("AUTH_USER", OsStr::new("previous")),
            ("AUTH_PASS", OsStr::from_bytes(b"\xff")),
        ],
        None,
    )
    .await
    .unwrap();
    assert_eq!(client.post("/api/auth/login", FORM).unwrap().status, 200);
    assert_eq!(client.post("/api/auth/setup", FORM).unwrap().status, 409);
}

#[tokio::test]
async fn a_non_utf8_location_never_selects_another_identity_source() {
    let dir = TempDir::new("native");
    let fallback =
        json!({"auth_user":"operator","auth_password_hash":mt_auth::legacy_sha256("fixture-pass")});
    dir.write("data/config.json", &serde_json::to_vec(&fallback).unwrap());
    let native_path = dir.path().join(OsStr::from_bytes(b"fixture-\xff"));
    let env = [
        ("AUTH_USER", OsStr::new("operator")),
        ("AUTH_PASS", OsStr::new("fixture-pass")),
    ];
    for key in ["MT_DATA_DIR", "MT_HOST_SOCKET"] {
        let mut values = env.to_vec();
        values.push((key, native_path.as_os_str()));
        assert!(
            start_native(dir.path(), &values, None).await.is_none(),
            "{key}"
        );
    }
}

#[tokio::test]
async fn unreadable_or_malformed_config_refuses_start_even_with_env() {
    for text in [
        None,
        Some("{"),
        Some("[]"),
        Some(r#"{"auth_user":null}"#),
        Some(r#"{"auth_password_hash":42}"#),
        Some(r#"{"auth_user":"saved"}"#),
        Some(r#"{"auth_password_hash":"stored-identity"}"#),
        Some(r#"{"auth_user":"saved","auth_password_hash":""}"#),
        Some(r#"{"auth_user":"saved","auth_password_hash":"incomplete-hash"}"#),
    ] {
        let dir = TempDir::new("config");
        match text {
            Some(text) => dir.write("config.json", text.as_bytes()),
            None => std::fs::create_dir(dir.path().join("config.json")).unwrap(),
        }
        assert!(start(
            dir.path(),
            &[("AUTH_USER", "operator"), ("AUTH_PASS", "fixture-pass")],
            None
        )
        .await
        .is_none());
    }
}

#[tokio::test]
async fn missing_file_needs_complete_env_and_no_known_host_identity() {
    let env = [("AUTH_USER", "operator"), ("AUTH_PASS", "fixture-pass")];
    for (stored_user, stored_hash, expected) in [("", "", true), ("prior", "fixture-hash", false)] {
        let dir = TempDir::new("missing");
        let document = json!({"version":1,"config":{"auth_user":stored_user,"auth_password_hash":stored_hash}});
        let host = MockModule::start(dir.path(), "host", Reply::json(&document.to_string())).await;
        let result = start(dir.path(), &env, Some(&host.socket)).await;
        assert_eq!(result.is_some(), expected);
        if let Some((_process, client)) = result {
            assert_eq!(client.post("/api/auth/login", FORM).unwrap().status, 200);
        }
    }
    let dir = TempDir::new("partial-env");
    assert!(start(
        dir.path(),
        &[
            ("AUTH_USER", "operator"),
            ("AUTH_PASSWORD_HASH", "hash-only-fixture")
        ],
        None
    )
    .await
    .is_none());
}

#[tokio::test]
async fn pending_requires_empty_environment_credentials() {
    let dir = TempDir::new("partial-pending");
    dir.write("config.json", EMPTY.as_bytes());
    let document = json!({"first_setup_pending":true,"version":1,"config":serde_json::from_str::<Value>(EMPTY).unwrap()});
    let host = MockModule::start(dir.path(), "host", Reply::json(&document.to_string())).await;
    assert!(start(
        dir.path(),
        &[("AUTH_PASSWORD_HASH", "partial-fixture")],
        Some(&host.socket)
    )
    .await
    .is_none());
}

#[tokio::test]
async fn only_explicit_disk_fields_and_authoritative_host_pending_enter_setup() {
    for (file, pending, expected) in [
        (None, Some(json!(true)), false),
        (Some("{}"), Some(json!(true)), false),
        (
            Some(r#"{"auth_user":"operator","auth_password_hash":""}"#),
            Some(json!(true)),
            false,
        ),
        (Some(EMPTY), None, false),
        (Some(EMPTY), Some(json!(false)), false),
        (Some(EMPTY), Some(json!("true")), false),
        (Some(EMPTY), Some(json!(true)), true),
    ] {
        let dir = TempDir::new("pending");
        if let Some(text) = file {
            dir.write("config.json", text.as_bytes());
        }
        let mut document =
            json!({"version": 1, "config": serde_json::from_str::<Value>(EMPTY).unwrap()});
        if let Some(pending) = pending {
            document["first_setup_pending"] = pending;
        }
        let host = MockModule::start(dir.path(), "host", Reply::json(&document.to_string())).await;
        let result = start(dir.path(), &[], Some(&host.socket)).await;
        assert_eq!(result.is_some(), expected);
        if let Some((_process, client)) = result {
            let received = host.requests().await;
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].method, "GET");
            assert_eq!(received[0].target, "/internal/config");
            assert_eq!(
                received[0].header("x-mt-internal-token"),
                Some(INTERNAL_TOKEN)
            );
            assert_eq!(
                client.get("/api/auth/status").unwrap().body,
                br#"{"need_auth":true,"auth_configured":false}"#
            );
            let setup = client.post("/api/auth/setup", FORM).unwrap();
            assert_eq!(setup.status, 503, "atomic host writer is not yet available");
            assert_eq!(client.post("/api/auth/login", FORM).unwrap().status, 409);
        }
    }
}

#[tokio::test]
async fn failed_tcp_activation_leaves_no_gateway_socket() {
    let dir = TempDir::new("bind-failure");
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = occupied.local_addr().unwrap().to_string();
    let env = [
        ("AUTH_USER", "operator"),
        ("AUTH_PASS", "fixture-pass"),
        ("MT_LISTEN", address.as_str()),
    ];
    assert!(start(dir.path(), &env, None).await.is_none());
    assert!(!dir.path().join("gateway.sock").exists());
}
