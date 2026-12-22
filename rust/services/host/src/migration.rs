//! The one-time `admin.migrate` call to `storaged` (DIFF-009).
//!
//! The marker lives in `runtime.db` so `browser.db` stays readable by the Python image.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use mt_store::migrate::media_root_cleanup::{
    MigrationLedger, RuntimeDb as Ledger, MEDIA_ROOT_EMPTY_CLEANUP,
};

use crate::hotswap::process::{internal_call, InternalCallError};
use crate::http::lock;
use crate::identity::{RootKey, HOST_GENERATION};
use crate::runtime_db::RuntimeDb;

/// How long to wait for `storaged` to accept connections.
pub const WAIT_FOR_WRITER: Duration = Duration::from_secs(30);
/// The migration rewrites tables of the user's library, so it gets a generous limit.
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
const RETRY_EVERY: Duration = Duration::from_millis(200);

/// Runs `admin.migrate` unless `runtime.db` says that its cleanup is done. Returns whether
/// it was done now.
///
/// # Errors
///
/// A Chinese description. The marker is written only after `storaged` confirmed, so the
/// next start tries again.
pub async fn run_once(
    runtime: &Mutex<RuntimeDb>,
    socket: &Path,
    root: &RootKey,
    wait: Duration,
) -> Result<bool, String> {
    if marker(runtime, |ledger| {
        ledger.is_applied(MEDIA_ROOT_EMPTY_CLEANUP)
    })? {
        return Ok(false);
    }
    let token = root.token("host", HOST_GENERATION);
    let deadline = Instant::now() + wait;
    let answer = loop {
        let answer = internal_call(
            socket,
            "POST",
            "/cmd/admin.migrate",
            Some("host@1"),
            &token,
            Some(r#"{"args":{}}"#),
            CALL_TIMEOUT,
        )
        .await;
        match answer {
            Ok(response) if response.is_success() => break response.body,
            Ok(response) => return Err(format!("storaged 返回 {}", response.status)),
            Err(InternalCallError::Connect(_)) if Instant::now() < deadline => {
                tokio::time::sleep(RETRY_EVERY).await;
            }
            Err(error) => return Err(format!("无法调用 storaged：{error}")),
        }
    };
    let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap_or_default();
    // Until a library is configured, `storaged` puts the cleanup off.
    if answer["result"]["media_root_cleanup"]["ran"] != true {
        return Ok(false);
    }
    marker(runtime, |ledger| {
        ledger.mark_applied(MEDIA_ROOT_EMPTY_CLEANUP)
    })?;
    Ok(true)
}

fn marker<T>(
    runtime: &Mutex<RuntimeDb>,
    action: impl FnOnce(&Ledger<'_>) -> Result<T, rusqlite::Error>,
) -> Result<T, String> {
    let runtime = lock(runtime);
    Ledger::open(runtime.connection())
        .and_then(|ledger| action(&ledger))
        .map_err(|error| format!("无法读写 runtime.db 中的迁移标记：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const RAN: &str = r#"{"result":{"media_root_cleanup":{"ran":true,"removed":2}}}"#;
    const PUT_OFF: &str = r#"{"result":{"media_root_cleanup":{"ran":false,"removed":0}}}"#;

    async fn storaged(
        socket: &Path,
        answer: (StatusCode, &'static str),
        root: RootKey,
    ) -> Arc<AtomicUsize> {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let app = axum::Router::new().route(
            "/cmd/admin.migrate",
            axum::routing::post(move |headers: HeaderMap| async move {
                let token = headers["x-mt-internal-token"].to_str().expect("token");
                assert_eq!(headers["x-mt-module"], "host@1");
                assert!(root.verify("host", 1, token));
                counter.fetch_add(1, Ordering::SeqCst);
                answer
            }),
        );
        let listener = tokio::net::UnixListener::bind(socket).expect("bind");
        tokio::spawn(async move { axum::serve(listener, app).await });
        calls
    }

    #[tokio::test]
    async fn it_waits_for_the_writer_and_runs_exactly_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = Mutex::new(RuntimeDb::open(dir.path()).expect("runtime.db"));
        let root = RootKey::from_bytes([3; 32]);
        let socket = dir.path().join("s.sock");
        let late = {
            let (socket, root) = (socket.clone(), root.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                storaged(&socket, (StatusCode::OK, RAN), root).await
            })
        };
        let wait = Duration::from_secs(10);
        assert_eq!(run_once(&runtime, &socket, &root, wait).await, Ok(true));
        assert_eq!(run_once(&runtime, &socket, &root, wait).await, Ok(false));
        assert_eq!(late.await.expect("server").load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_call_leaves_the_marker_unset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = Mutex::new(RuntimeDb::open(dir.path()).expect("runtime.db"));
        let root = RootKey::from_bytes([3; 32]);
        let absent = dir.path().join("absent.sock");
        let gone = run_once(&runtime, &absent, &root, Duration::from_millis(50)).await;
        assert!(gone.expect_err("no writer").contains("storaged"));

        let socket = dir.path().join("s.sock");
        let failure = (StatusCode::INTERNAL_SERVER_ERROR, "");
        let calls = storaged(&socket, failure, root.clone()).await;
        for _ in 0..2 {
            let refused = run_once(&runtime, &socket, &root, Duration::from_secs(1)).await;
            assert!(refused.expect_err("refused").contains("500"));
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "not suppressed by a marker"
        );
    }

    #[tokio::test]
    async fn a_cleanup_that_was_put_off_is_asked_for_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = Mutex::new(RuntimeDb::open(dir.path()).expect("runtime.db"));
        let root = RootKey::from_bytes([3; 32]);
        let socket = dir.path().join("s.sock");
        let calls = storaged(&socket, (StatusCode::OK, PUT_OFF), root.clone()).await;
        for _ in 0..2 {
            let answer = run_once(&runtime, &socket, &root, Duration::from_secs(1)).await;
            assert_eq!(answer, Ok(false));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
