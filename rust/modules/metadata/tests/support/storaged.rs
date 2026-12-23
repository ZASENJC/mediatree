use std::collections::BTreeSet;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac as _};
use sdk::testkit::FakeStoraged;
use serde_json::{json, Value};
use sha2::Sha256;
use storage_api::{CommandName, COMMANDS};

const ROOT_KEY: [u8; 32] = [7; 32];

/// 独立的 `mt-storaged` 进程。
pub struct Storaged {
    child: Mutex<Child>,
    socket: PathBuf,
    refused: Mutex<BTreeSet<String>>,
}

impl Storaged {
    pub fn start(directory: &Path, data: &Path) -> Arc<Self> {
        let socket = directory.join("real-storaged.sock");
        let log = directory.join("storaged.log");
        let output = fs::File::create(&log).unwrap();
        let child = Command::new(program())
            .env_clear()
            .env("MT_SOCKET", &socket)
            .env("MT_DATA_DIR", data)
            .env("MT_INTERNAL_ROOT", hex(&ROOT_KEY))
            .stdin(Stdio::null())
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .spawn()
            .unwrap();
        let storaged = Self {
            child: Mutex::new(child),
            socket,
            refused: Mutex::default(),
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while UnixStream::connect(&storaged.socket).is_err() {
            let log = || fs::read_to_string(&log).unwrap();
            assert!(
                Instant::now() < deadline,
                "storaged did not start: {}",
                log()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Arc::new(storaged)
    }

    /// 替身照常管理租约和记录命令，元数据命令转给真实进程执行。
    pub fn serve(self: &Arc<Self>, fake: &FakeStoraged) {
        for command in COMMANDS {
            let command = *command;
            if command.as_str().starts_with("metadata.") {
                let storaged = Arc::clone(self);
                fake.on(command.as_str(), move |args| {
                    // 替身在工作线程里调用，不能把它堵住。
                    if storaged.refused.lock().unwrap().contains(command.as_str()) {
                        return Err((500, "internal".to_owned()));
                    }
                    tokio::task::block_in_place(|| storaged.run(command, args))
                });
            }
        }
    }

    /// 让 `command` 写不进去，或恢复正常。
    pub fn refuse(&self, command: &str, refuse: bool) {
        let mut refused = self.refused.lock().unwrap();
        if refuse {
            refused.insert(command.to_owned());
        } else {
            refused.remove(command);
        }
    }

    pub fn run(&self, command: CommandName, args: &Value) -> Result<Value, (u16, String)> {
        if !command.requires_lease() {
            return self.post(command.as_str(), &json!({ "args": args }));
        }
        let scope = format!("library:{}", args["media_root"].as_str().unwrap());
        let wanted = json!({ "args": { "scope": scope, "holder": "test", "ttl_ms": 5000 } });
        let grant = self.post("lease.acquire", &wanted)?;
        let body = json!({ "args": args, "scope": scope, "fence": grant["fence"] });
        let result = self.post(command.as_str(), &body);
        let release = json!({ "args": { "scope": scope, "fence": grant["fence"] } });
        self.post("lease.release", &release)?;
        result
    }

    fn post(&self, name: &str, body: &Value) -> Result<Value, (u16, String)> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&ROOT_KEY).unwrap();
        mac.update(b"metadata@1");
        let token = hex(&mac.finalize().into_bytes());
        let body = body.to_string();
        let request = format!(
            "POST /cmd/{name} HTTP/1.1\r\nHost: storaged\r\nConnection: close\r\n\
             Content-Type: application/json\r\nX-MT-Module: metadata@1\r\n\
             X-MT-Internal-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let mut socket = UnixStream::connect(&self.socket).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
        let body = answer.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        let answer: Value = serde_json::from_str(body).unwrap_or_default();
        if status == 200 {
            Ok(answer["result"].clone())
        } else {
            eprintln!("storaged refused {name}: {answer}");
            Err((status, answer["code"].as_str().unwrap_or("").to_owned()))
        }
    }
}

impl Drop for Storaged {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// 编译并返回 `mt-storaged`。模块不能依赖服务 crate，所以不能用 `CARGO_BIN_EXE_`。
fn program() -> PathBuf {
    static BUILT: Once = Once::new();
    BUILT.call_once(|| {
        let built = Command::new(env!("CARGO"))
            .args(["build", "--quiet", "-p", "storaged", "--bin", "mt-storaged"])
            .current_dir(super::repository().join("rust"))
            .status()
            .unwrap();
        assert!(built.success(), "cannot build mt-storaged");
    });
    let test = std::env::current_exe().unwrap();
    test.ancestors()
        .map(|directory| directory.join("mt-storaged"))
        .find(|program| program.is_file())
        .expect("mt-storaged is next to the test binaries")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
