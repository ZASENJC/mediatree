//! `MT_NET_OFFLINE=1` opens no connection, whatever the build. The variable is
//! process-wide, so this file holds a single test.

use std::net::TcpListener;
use std::time::Duration;

use mt_net::{transport_from_env, Client, Hosts, NetError, Policy, Request, Source, MAX_BODY};
use tokio::time::Instant;

#[tokio::test]
async fn offline_mode_never_connects() {
    std::env::set_var("MT_NET_OFFLINE", "1");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let policy = Policy {
        source: Source::Builtin,
        hosts: Hosts::new([&address]).unwrap(),
        min_interval: Duration::ZERO,
        timeout: Duration::from_secs(1),
        max_body: MAX_BODY,
        max_redirects: 5,
    };
    let client = Client::new(transport_from_env().unwrap(), policy);
    let deadline = Instant::now() + Duration::from_secs(1);
    let refused = client.fetch(Request::get(format!("http://{address}/")), deadline);
    assert!(matches!(refused.await, Err(NetError::NotRecorded(_))));
    let accepted = listener.accept().map(|_| ()).map_err(|error| error.kind());
    assert_eq!(accepted, Err(std::io::ErrorKind::WouldBlock));
}
