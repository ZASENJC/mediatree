//! The proxy set for the whole system, as `reqwest` finds it in the environment.
#![cfg(feature = "online")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::time::Duration;

use mt_net::{Hop, NetError, Online, Source, Transport};
use tokio::time::Instant;
use url::Url;

const RERUN: &str = "MT_NET_TEST_BEHIND_PROXY";

/// The environment cannot be changed safely in a running test, so the test starts itself.
// DIFF-103
#[test]
fn only_builtin_sources_use_the_system_proxy() {
    if std::env::var_os(RERUN).is_some() {
        return behind_a_proxy();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nproxy");
        }
    });
    let name = "only_builtin_sources_use_the_system_proxy";
    let mut rerun = Command::new(std::env::current_exe().unwrap());
    for variable in ["no_proxy", "NO_PROXY", "REQUEST_METHOD"] {
        rerun.env_remove(variable);
    }
    let output = rerun
        .args(["--exact", name])
        .envs([(RERUN, "1"), ("http_proxy", &proxy)])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
}

#[tokio::main(flavor = "current_thread")]
async fn behind_a_proxy() {
    let online = Online::new().unwrap();
    let send = |source| {
        online.send(Hop {
            method: "GET".to_string(),
            url: Url::parse("http://localhost:9/").unwrap(),
            headers: Vec::new(),
            body: None,
            source,
            timeout: Duration::from_secs(10),
            deadline: Instant::now() + Duration::from_secs(10),
            max_body: 16,
        })
    };
    let answer = send(Source::Builtin).await.unwrap();
    assert_eq!(&answer.body[..], b"proxy");
    // Without the proxy the name is resolved here, and leads to this machine.
    let refused = send(Source::ThirdParty).await;
    assert!(
        matches!(refused, Err(NetError::AddressNotAllowed { .. })),
        "{refused:?}"
    );
}
