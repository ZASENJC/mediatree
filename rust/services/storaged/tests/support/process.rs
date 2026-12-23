//! The real program, and disks of its own for it.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::Value as Json;
use storaged::auth::RootKey;

use super::Scratch;

pub struct Process {
    pub child: Child,
    pub socket: PathBuf,
}

impl Process {
    /// Starts `mt-storaged` on the data directory `data` and waits until it listens.
    pub fn start(data: &Path) -> Self {
        let socket = data.join("s.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_mt-storaged"))
            .env("MT_INTERNAL_ROOT", "07".repeat(32))
            .env("MT_SOCKET", &socket)
            .env("MT_DATA_DIR", data)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        while UnixStream::connect(&socket).is_err() {
            std::thread::sleep(Duration::from_millis(2));
        }
        Self { child, socket }
    }

    /// Runs one command as `module` and returns the status and the answer. `None` when the
    /// process died first.
    pub fn call(socket: &Path, module: &str, name: &str, body: &Json) -> Option<(u16, Json)> {
        let token = RootKey::new([7; 32]).token(module, 1);
        let body = body.to_string();
        let mut stream = UnixStream::connect(socket).ok()?;
        let head = format!(
            "POST /cmd/{name} HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\
             X-MT-Module: {module}@1\r\nX-MT-Internal-Token: {token}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).ok()?;
        stream.write_all(body.as_bytes()).ok()?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply).ok()?;
        let (head, body) = reply.split_once("\r\n\r\n")?;
        let status = head.split(' ').nth(1)?.parse().ok()?;
        Some((status, serde_json::from_str(body).ok()?))
    }

    pub fn kill(mut self) {
        let _ = self.child.kill();
        self.child.wait().unwrap();
    }
}

/// Runs `inner` of this program again with a file system of its own at `$MOUNT`. Needs user
/// namespaces; without them the test is skipped.
pub fn on_a_disk(inner: &str, options: &str) {
    let directory = Scratch::new("disk");
    let script = r#"mount -t tmpfs -o "$1" tmpfs "$2" || exit 77
        MOUNT="$2" exec "$3" --exact "$4" --ignored --nocapture"#;
    let output = Command::new("unshare")
        .args([
            "--user",
            "--map-current-user",
            "--keep-caps",
            "--mount",
            "sh",
            "-c",
            script,
            "sh",
        ])
        .arg(options)
        .arg(directory.path())
        .arg(std::env::current_exe().unwrap())
        .arg(inner)
        .output();
    let Ok(output) = output else {
        return eprintln!("skipped: unshare is not installed");
    };
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(77) || text.contains("unshare failed") {
        return eprintln!("skipped: user namespaces are not available");
    }
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

pub fn mounted() -> PathBuf {
    PathBuf::from(std::env::var_os("MOUNT").expect("run by on_a_disk"))
}
