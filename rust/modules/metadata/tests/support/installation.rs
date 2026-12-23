//! 一套真实的安装：host、storaged、gateway、插件进程和本模块，上游由 `fixtures/upstream` 回放。

use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{repository, Movies, Seed};

// 机器忙的时候，插件要一两分钟才编译完。
const PATIENCE: Duration = Duration::from_secs(240);
pub const TOKEN: &str = "not-a-real-token";
/// `admin:a-test-password`
const LOGIN: &str = "Basic YWRtaW46YS10ZXN0LXBhc3N3b3Jk";

/// 几套安装同时编译插件，会超过 host 等插件就绪的 30 秒。
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

pub struct Installation {
    host: Child,
    directory: PathBuf,
    port: u16,
    _temporary: tempfile::TempDir,
    _alone: MutexGuard<'static, ()>,
}

impl Drop for Installation {
    fn drop(&mut self) {
        if std::thread::panicking() {
            println!("{}", self.logs());
        }
        // host 收到 SIGTERM 会先结束它的子进程。
        let asked = Command::new("kill")
            .arg(self.host.id().to_string())
            .status();
        if !asked.is_ok_and(|status| status.success()) {
            let _ = self.host.kill();
        }
        let _ = self.host.wait();
    }
}

impl Installation {
    /// 带三个内置插件，数据库的初始内容是 `seed`。返回时可以请求本模块的接口。
    pub fn start(seed: &Seed) -> Self {
        Self::build(None, |_| seed.clone())
    }

    /// 另外带上扫描模块。`prepare` 在媒体目录里放好文件，返回数据库的初始内容。
    pub fn with_scans(prepare: impl FnOnce(&Path) -> Seed) -> Self {
        Self::build(Some("scan"), prepare)
    }

    /// 另外带上图片模块。上游只有一张图片，地址是 `url`。
    pub fn with_picture(seed: &Seed, url: &str) -> Self {
        Self::build(Some("artwork"), |media| {
            let upstream = media.with_file_name("upstream");
            fs::create_dir(&upstream).unwrap();
            fs::write(upstream.join("picture"), "picture").unwrap();
            let tape = json!({
                "replay_key": format!("GET {url}"), "status": 200, "content_type": "image/png",
                "body_path": "picture",
                "body_sha256": "2cea274d0bedc39ec4ab6ba9e59ec889e3ed6fb56a1cf088a64d9b383378dc97",
            });
            fs::write(upstream.join("tape.jsonl"), tape.to_string()).unwrap();
            seed.clone()
        })
    }

    fn build(extra: Option<&str>, prepare: impl FnOnce(&Path) -> Seed) -> Self {
        let alone = ONE_AT_A_TIME.lock();
        let alone = alone.unwrap_or_else(PoisonError::into_inner);
        let temporary = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        let directory = temporary.path().to_owned();
        lay_out(&directory.join("app"), extra);
        for name in ["data", "media"] {
            fs::create_dir(directory.join(name)).unwrap();
        }
        let seed = prepare(&directory.join("media"));
        seed.write(&directory.join("data/browser.db"));
        let mut upstream = directory.join("upstream");
        if !upstream.exists() {
            upstream = repository().join("fixtures/upstream");
        }
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let host = Command::new(directory.join("app/bin/mt-host"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("MEDIATREE_BASE_DIR", directory.join("app"))
            .env("DATA_DIR", directory.join("data"))
            .env("MEDIA_ROOT", directory.join("media"))
            .env("MT_RUN_ROOT", directory.join("run"))
            .env("PORT", port.to_string())
            .env("MT_LISTEN", format!("127.0.0.1:{port}"))
            .env("AUTH_USER", "admin")
            .env("AUTH_PASS", "a-test-password")
            .env("TMDB_ACCESS_TOKEN", TOKEN)
            .env("MT_NET_OFFLINE", "1")
            .env("MT_NET_REPLAY_DIR", upstream)
            .stdin(Stdio::null())
            .stderr(fs::File::create(directory.join("output")).unwrap())
            .spawn()
            .unwrap();
        let home = Self {
            host,
            directory,
            port,
            _temporary: temporary,
            _alone: alone,
        };
        home.until("the module", |home| home.get("/api/scrapers").0 == 200);
        home
    }

    pub fn until(&self, what: &str, check: impl Fn(&Self) -> bool) {
        let started = Instant::now();
        while !check(self) {
            assert!(started.elapsed() < PATIENCE, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn media(&self) -> PathBuf {
        self.directory.join("media")
    }

    pub fn data(&self) -> PathBuf {
        self.directory.join("data")
    }

    pub fn logs(&self) -> String {
        fs::read_to_string(self.directory.join("output")).unwrap_or_default()
    }

    pub fn movies(&self) -> Movies {
        super::movies(&self.data().join("browser.db"))
    }

    pub fn edit(&self, sql: &str) {
        super::edit(&self.data().join("browser.db"), sql);
    }

    pub fn get(&self, path: &str) -> (u16, Value) {
        self.send("GET", path, "application/json", b"")
    }

    pub fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        self.send(
            "POST",
            path,
            "application/json",
            body.to_string().as_bytes(),
        )
    }

    /// 连不上时状态码是 0。
    pub fn send(&self, method: &str, path: &str, kind: &str, body: &[u8]) -> (u16, Value) {
        let mut answer = Vec::new();
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", self.port)) {
            // 1.0 版的应答不分块，读到连接关闭为止。
            let head = format!(
                "{method} {path} HTTP/1.0\r\nhost: localhost\r\nauthorization: {LOGIN}\r\n\
                 content-type: {kind}\r\ncontent-length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.read_to_end(&mut answer);
        }
        let answer = String::from_utf8_lossy(&answer);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or_default();
        let status = head.split(' ').nth(1).and_then(|code| code.parse().ok());
        (
            status.unwrap_or(0),
            serde_json::from_str(body).unwrap_or_default(),
        )
    }
}

/// 按发布包的布局摆放程序和插件。
fn lay_out(app: &Path, extra: Option<&str>) {
    let programs = ["mt-host", "mt-storaged", "mt-gateway", "mt-plugin-runner"];
    let mut packages = vec!["host", "storaged", "gateway", "plugin-runner"];
    packages.extend(extra);
    let packages: Vec<_> = packages
        .iter()
        .flat_map(|package| ["-p", package])
        .collect();
    let built = build(
        &repository().join("rust"),
        &[&packages[..], &["--bins"]].concat(),
    );
    let copy = |from: &Path, to: PathBuf| {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(from, &to).unwrap_or_else(|error| panic!("{}: {error}", from.display()));
    };
    for program in programs {
        let found = built.iter().find(|file| file.ends_with(program)).unwrap();
        copy(found, app.join("bin").join(program));
    }
    let module = Path::new(env!("CARGO_MANIFEST_DIR"));
    let home = app.join("modules/metadata");
    copy(&module.join("module.json"), home.join("module.json"));
    copy(
        Path::new(env!("CARGO_BIN_EXE_mod-metadata")),
        home.join("bin/mod-metadata"),
    );
    if let Some(extra) = extra {
        let home = app.join("modules").join(extra);
        let name = format!("mod-{extra}");
        let program = built.iter().find(|file| file.ends_with(&name));
        copy(program.unwrap(), home.join("bin").join(name));
        copy(
            &module.join("..").join(extra).join("module.json"),
            home.join("module.json"),
        );
    }
    for name in ["tmdb", "bangumi", "javdatabase"] {
        let source = repository().join("rust/plugins").join(name);
        let component = component(&source);
        let entry = component.file_name().unwrap();
        copy(&component, app.join("plugins").join(name).join(entry));
        copy(
            &source.join("plugin.json"),
            app.join("plugins").join(name).join("plugin.json"),
        );
    }
    fs::write(app.join("VERSION"), "1.2.00\n").unwrap();
    fs::create_dir_all(app.join("frontend/dist")).unwrap();
    fs::write(app.join("frontend/dist/index.html"), "<html></html>").unwrap();
}

/// 编译 `source` 里的插件，返回组件的路径。
pub fn component(source: &Path) -> PathBuf {
    let arguments = ["--locked", "--release", "--target", "wasm32-wasip2"];
    let mut built = build(source, &arguments);
    built.retain(|file| file.extension().is_some_and(|kind| kind == "wasm"));
    built.pop().expect("cargo reports the component")
}

/// 返回 cargo 报告的产物；路径随 `CARGO_TARGET_DIR` 变化，所以不自己拼。
fn build(directory: &Path, arguments: &[&str]) -> Vec<PathBuf> {
    let output = Command::new(env!("CARGO"))
        .args(["build", "--quiet", "--message-format=json"])
        .args(arguments)
        .current_dir(directory)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{}: {errors}", directory.display());
    let output = String::from_utf8(output.stdout).unwrap();
    let messages = output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok());
    let files = messages.filter_map(|message| message["filenames"].as_array().cloned());
    let files = files
        .flatten()
        .filter_map(|file| file.as_str().map(PathBuf::from));
    files.collect()
}
