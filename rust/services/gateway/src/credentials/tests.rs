//! Clients that hang up during a login. The slots show how far a check has come, so nothing
//! here depends on how fast this machine is.

use super::*;
use crate::gateway::GatewayConfig;
use crate::routing::RoutingTable;
use crate::server::{serve, Limits};
use crate::throttle::Policy;
use futures_util::FutureExt;
use std::net::Ipv4Addr;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};

const HERE: Option<IpAddr> = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));

/// One password is checked at a time, and one failure is enough to have to wait.
fn strict_gateway() -> Arc<Gateway> {
    let hour = Duration::from_secs(3600);
    let mut config = GatewayConfig::api_only(".", "test");
    config.throttle = Policy {
        free_failures: 1,
        first_delay: hour,
        private_max_delay: hour,
        ..Policy::default()
    };
    let account = AuthConfig::with_hash("admin", mt_auth::hash_password("right"));
    let mut gateway = Gateway::new(config, account, RoutingTable::empty());
    gateway.password_checks = Arc::new(Semaphore::new(1));
    Arc::new(gateway)
}

async fn until(what: &str, mut reached: impl FnMut() -> bool) {
    let waiting = async {
        while !reached() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(30), waiting).await;
    waited.unwrap_or_else(|_| panic!("never happened: {what}"));
}

/// DIFF-096
#[test]
fn hanging_up_while_the_password_is_checked_does_not_avoid_the_count() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let gateway = strict_gateway();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let limits = Limits {
            connections: 8,
            head: Duration::from_secs(60),
            upload_pause: Duration::from_secs(60),
        };
        let stop = watch::Sender::new(false);
        let router = crate::build_router(Arc::clone(&gateway));
        tokio::spawn(serve(listener, router, limits, stop.subscribe()));
        // Every open connection holds the gateway as well.
        let without_clients = Arc::strong_count(&gateway);

        // The check gets its slot but not the only thread it could run on.
        let (release, busy) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || busy.recv());
        let body = r#"{"username":"admin","password":"wrong"}"#;
        let request = format!(
            "POST /api/auth/login HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\n\
             content-length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        let slots = &gateway.password_checks;
        until("the check has a slot", || slots.available_permits() == 0).await;
        drop(client);
        until("the gateway forgets the connection", || {
            Arc::strong_count(&gateway) == without_clients
        })
        .await;
        assert_eq!(
            slots.available_permits(),
            0,
            "the slot went with the client"
        );
        assert!(gateway.throttle.blocked(HERE).is_none());

        drop(release);
        until("the check ends", || slots.available_permits() == 1).await;
        assert!(gateway.throttle.blocked(HERE).is_some());
    });
}

/// DIFF-096: whoever hangs up in the queue learned nothing, so there is nothing to count.
#[tokio::test]
async fn hanging_up_in_the_queue_leaves_the_password_unchecked() {
    let gateway = strict_gateway();
    let slot = gateway.password_checks.try_acquire().unwrap();
    for password in ["wrong", "right"] {
        let body = json!({ "username": "admin", "password": password });
        assert!(gateway.login(&body, HERE).now_or_never().is_none());
    }
    drop(slot);
    assert_eq!(gateway.password_checks.available_permits(), 1);
    let auth = gateway.auth();
    for password in ["wrong", "right"] {
        let digest = gateway
            .throttle
            .digest(auth.state.stored(), "admin", password);
        assert_eq!(gateway.throttle.recall(HERE, &digest.unwrap()), None);
    }
    assert!(gateway.throttle.blocked(HERE).is_none());
}
