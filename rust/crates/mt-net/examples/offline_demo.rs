//! `MT_NET_OFFLINE=1` in one command, for the acceptance record.
//!
//! ```text
//! $ cargo run -q -p mt-net --example offline_demo
//! MT_NET_OFFLINE=... is_offline() = false
//! fetch -> transport error: error sending request for url (http://127.0.0.1:9/anything)
//!
//! $ MT_NET_OFFLINE=1 cargo run -q -p mt-net --example offline_demo
//! MT_NET_OFFLINE=1 is_offline() = true
//! fetch -> network access is disabled (MT_NET_OFFLINE=1); refusing to request http://127.0.0.1:9/anything
//! ```
//!
//! Port 9 is the discard port: nothing listens there, so the "online" run fails at
//! connect time and the offline run never leaves the process. Neither run touches a
//! real remote host. The assertions in `tests/offline_and_redirects.rs` are the
//! authoritative version (they count `accept()` calls on a listener this process
//! owns); this binary exists so a reviewer can see the behaviour without reading a
//! test.

use mt_net::{Allowlist, Client, HttpTransport, OFFLINE_ENV};

fn main() {
    let transport = match HttpTransport::new() {
        Ok(transport) => transport,
        Err(error) => {
            println!("cannot build the transport: {error}");
            std::process::exit(1);
        }
    };
    println!(
        "{OFFLINE_ENV}={:?} -> HttpTransport::is_offline() = {}",
        std::env::var(OFFLINE_ENV).unwrap_or_else(|_| "<unset>".to_string()),
        transport.is_offline()
    );

    let client = Client::new(
        Allowlist::new(["127.0.0.1"]).expect("valid host"),
        transport,
    );
    match client.fetch("http://127.0.0.1:9/anything") {
        Ok(response) => println!("UNEXPECTED: got HTTP {}", response.status),
        Err(error) => println!("fetch -> {error}"),
    }
}
