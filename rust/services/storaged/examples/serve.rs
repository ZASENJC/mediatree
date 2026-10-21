//! Runs `storaged` on a Unix socket, for the cross-process acceptance run and for
//! manual exploration.
//!
//! Usage: `cargo run -p storaged --example serve -- <data-dir> <socket> <token>`
//!
//! This is the shape `mt-host` will use: the data directory and the socket path
//! come from the environment (`03-contracts.md` §3.1 names `MT_DATA_DIR`,
//! `MT_SOCKET`, `MT_INTERNAL_TOKEN`), the database is `<data-dir>/browser.db`, and
//! the process runs until SIGTERM. The example keeps the arguments explicit rather
//! than reading the environment so a test can run several instances side by side.

use std::path::PathBuf;
use std::sync::Arc;

use storaged::http::{self, AppState, HttpConfig};
use storaged::service::ServiceConfig;
use storaged::{Writer, DATABASE_FILE};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        eprintln!("usage: serve <data-dir> <socket> <token>");
        std::process::exit(2);
    }
    let data_dir = PathBuf::from(&args[0]);
    let socket = PathBuf::from(&args[1]);
    let token = args[2].clone();

    std::fs::create_dir_all(&data_dir)?;
    let writer = Writer::open(data_dir.join(DATABASE_FILE), &data_dir)?;
    let service = Arc::new(storaged::Service::new(writer, ServiceConfig::default()));
    let state = AppState::new(service, HttpConfig::production(token));

    // Ctrl-C or SIGTERM ends the accept loop; the socket file is left in place,
    // which is deliberate: `serve_uds` removes a stale socket on the next start, and
    // leaving it proves that path works.
    http::serve_uds(&socket, state, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
