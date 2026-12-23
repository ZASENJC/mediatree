//! The shipped binary behind a stub host.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::timeout;

use super::host::{root_hex, root_key, StubHost};

#[derive(Debug)]
pub struct Binary {
    pub child: Child,
    pub port: u16,
    /// Everything the process wrote to stdout so far.
    pub log: std::sync::Arc<std::sync::Mutex<String>>,
}

impl Binary {
    /// How the host starts the gateway. `extra` adds environment variables.
    pub fn command(directory: &Path, host: &StubHost, extra: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mt-gateway"));
        command
            .env_clear()
            .env("MT_DATA_DIR", directory)
            .env("MT_SOCKET", directory.join("gateway/1.sock"))
            .env("MT_HOST_SOCKET", &host.socket)
            .env("MT_INTERNAL_TOKEN", root_key().token("gateway", 1))
            .env("MT_INTERNAL_ROOT", root_hex())
            .env("MT_LISTEN", "127.0.0.1:0")
            .envs(extra.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command
    }

    /// Start on a free loopback port and wait until it is open.
    pub async fn start(directory: &Path, host: &StubHost, extra: &[(&str, &str)]) -> Self {
        let mut command = Self::command(directory, host, extra);
        let mut child = command.spawn().expect("start mt-gateway");
        let log = std::sync::Arc::default();
        let sink: std::sync::Arc<std::sync::Mutex<String>> = std::sync::Arc::clone(&log);
        let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let mut log = sink.lock().unwrap();
                log.push_str(&line);
                log.push('\n');
            }
        });
        let mut lines = BufReader::new(child.stderr.take().expect("stderr")).lines();
        let port = timeout(Duration::from_secs(25), async {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(address) = line.strip_prefix("mt-gateway: HTTP 监听 ") {
                    return address.parse::<std::net::SocketAddr>().unwrap().port();
                }
            }
            panic!("the gateway exited before listening");
        })
        .await
        .expect("the gateway listens");
        // Keep draining so the process never blocks on a full pipe.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        Self { child, port, log }
    }

    /// Wait until the gateway says so.
    pub async fn ready(&self, directory: &Path) {
        let socket = directory.join("gateway/1.sock");
        let token = root_key().token("gateway", 1);
        super::eventually("the gateway is ready", || async {
            super::probe(&socket, "/internal/ready", &token).await == Some(200)
        })
        .await;
    }

    pub fn terminate(&self) {
        let pid = self.child.id().expect("running").to_string();
        let sent = std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status();
        assert!(sent.expect("kill").success());
    }
}
