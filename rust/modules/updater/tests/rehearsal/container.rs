//! 一个装好的 MediaTree，进程都是真实的，常驻的 `mt-host` 相当于容器的 1 号进程。

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::support::{file, repository, text, Package, Signer, Site};

pub const BASE: &str = "1.2.00";
const MODULES: [&str; 5] = ["catalog", "user-state", "scan", "backup", "updater"];
const EPISODES: usize = 12;
pub const SOON: Duration = Duration::from_secs(40);
/// host 确认新版本可用要 60 秒，熔断和重试也在这个时间以内。
pub const TRIAL: Duration = Duration::from_secs(100);

/// 应用包有 8 MiB 的录制上限，所以包里放的是转去执行真实程序的脚本。
pub fn runs(program: &str) -> String {
    let built = Path::new(env!("CARGO_BIN_EXE_mod-updater")).with_file_name(program);
    assert!(built.is_file(), "build {} first", built.display());
    format!("exec {} \"$@\"\n", built.display())
}

pub fn script(name: &str, body: &str) -> crate::support::Member {
    file(name, format!("#!/bin/sh\n{body}"))
}

/// 完整可用的一个版本。
pub fn release(version: &str) -> Package {
    let mut package = Package::new(version);
    for program in ["mt-host", "mt-storaged", "mt-gateway"] {
        package = package.with(script(&format!("bin/{program}"), &runs(program)));
    }
    for id in MODULES {
        let program = format!("mod-{id}");
        let manifest = repository().join(format!("rust/modules/{id}/module.json"));
        let manifest = fs::read(manifest).unwrap();
        package = package
            .with(file(&format!("modules/{id}/module.json"), manifest))
            .with(script(
                &format!("modules/{id}/bin/{program}"),
                &runs(&program),
            ));
    }
    package
}

pub struct Container {
    /// 常驻的 `mt-host`。
    process: Child,
    dir: PathBuf,
    port: u16,
    token: String,
    _temporary: tempfile::TempDir,
}

impl Drop for Container {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let output = fs::read_to_string(self.dir.join("output")).unwrap_or_default();
            let lines: Vec<_> = output.lines().collect();
            println!("{}", lines[lines.len().saturating_sub(80)..].join("\n"));
        }
        self.cut_power();
        let _ = self.process.wait();
    }
}

impl Container {
    /// 装好镜像版本 [`BASE`]，建好管理员和一个媒体库。`published` 是 GitHub 上的版本。
    pub fn new(published: &[Package]) -> Self {
        // 上级目录可被同组写入时，套接字会被拒绝。
        let private = fs::Permissions::from_mode(0o700);
        let temporary = tempfile::Builder::new()
            .permissions(private)
            .tempdir_in("/tmp")
            .unwrap();
        let dir = temporary.path().to_path_buf();
        release(BASE).unpack(&dir.join("image/base"));
        Signer::new("release-1", 1).trust(&dir.join("image/keys"));
        publish(&dir, published);
        for name in ["data", "bin"] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        let docker = dir.join("bin/docker");
        let calls = dir.join("docker-calls");
        fs::write(
            &docker,
            format!("#!/bin/sh\necho \"$@\" >> {}\n", calls.display()),
        )
        .unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o755)).unwrap();
        for episode in 1..=EPISODES {
            let name = dir.join(format!("media/anime/Show/{episode:02}.mkv"));
            fs::create_dir_all(name.parent().unwrap()).unwrap();
            fs::write(name, vec![0; episode]).unwrap();
        }
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let mut container = Self {
            process: start(&dir, port),
            dir,
            port,
            token: String::new(),
            _temporary: temporary,
        };
        container.set_up();
        container
    }

    fn set_up(&mut self) {
        let account = json!({ "username": "admin", "password": "a-test-password" });
        let token = until(SOON, "the account", || {
            Some(self.post("/api/auth/setup", &account).ok()?["token"].clone())
        });
        self.token = text(&token).to_owned();
        let root = self.dir.join("media/anime");
        let library = json!({ "media_root": root, "scraper": "none", "enabled": true });
        let libraries = json!({ "libraries": [library] });
        until(SOON, "the library", || {
            self.post("/api/setup/save", &libraries).ok()
        });
        until(SOON, "the first scan", || {
            (self.movies("movies")?.len() == EPISODES).then_some(())
        });
    }

    // ---- 容器 ----

    /// 断电：先让所有进程同时停住，再一起强杀。
    pub fn cut_power(&self) {
        let mut stopped: Vec<u32> = Vec::new();
        loop {
            let running = self.processes().into_keys();
            let running: Vec<_> = running.filter(|id| !stopped.contains(id)).collect();
            if running.is_empty() {
                break;
            }
            signal("-STOP", &running);
            stopped.extend(running);
        }
        signal("-KILL", &stopped);
        until(SOON, "the end of every process", || {
            let left = |id: &u32| *id != self.process.id() && process(*id).is_some();
            (!stopped.iter().any(left)).then_some(())
        });
        // 重新开机后系统的开机编号会变，host 靠它知道上次不是启动失败。
        let record = self.pointer("starting");
        if let [version, attempt, _] = record.split_whitespace().collect::<Vec<_>>()[..] {
            let starting = self.dir.join("data/releases/starting");
            fs::write(starting, format!("{version} {attempt} before\n")).unwrap();
        }
    }

    pub fn start(&mut self) {
        self.process.wait().unwrap();
        self.process = start(&self.dir, self.port);
    }

    /// `docker stop`。
    pub fn stop(&mut self) {
        signal("-TERM", &[self.process.id()]);
        assert!(self.process.wait().unwrap().success());
    }

    /// 常驻的 `mt-host` 从未结束过，否则真实的容器会跟着停下。
    pub fn is_running(&mut self) -> bool {
        self.process.try_wait().unwrap().is_none()
    }

    /// 常驻的 `mt-host` 和它下面的所有进程。它会收养孤儿，所以残留的也在内。
    fn processes(&self) -> BTreeMap<u32, String> {
        let all: BTreeMap<u32, (u32, String)> = fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .filter_map(|id| Some((id, process(id)?)))
            .collect();
        let is_ours = |id: &u32| {
            let mut id = *id;
            while id != self.process.id() {
                match all.get(&id) {
                    Some((parent, _)) => id = *parent,
                    None => return false,
                }
            }
            true
        };
        let ours = all.iter().filter(|(id, _)| is_ours(id));
        ours.map(|(id, (_, name))| (*id, name.clone())).collect()
    }

    // ---- 接口 ----

    fn send(&self, method: &str, path: &str, kind: &str, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).ok()?;
        stream.set_read_timeout(Some(SOON)).ok()?;
        // 1.0 的回答不分块，也不保持连接。
        write!(
            stream,
            "{method} {path} HTTP/1.0\r\nhost: localhost\r\nauthorization: Bearer {}\r\n\
             content-type: {kind}\r\ncontent-length: {}\r\n\r\n",
            self.token,
            body.len()
        )
        .ok()?;
        stream.write_all(body).ok()?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).ok()?;
        let end = answer.windows(4).position(|bytes| bytes == b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&answer[..end]).into_owned();
        let status = head.split(' ').nth(1)?.parse().ok()?;
        Some((status, answer.split_off(end + 4)))
    }

    /// 没有人回答，或回答不是 200 时，`Err` 里是回答的内容。
    pub fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        let answer = self.send(
            "POST",
            path,
            "application/json",
            body.to_string().as_bytes(),
        );
        success(answer).map(|body| serde_json::from_slice(&body).unwrap())
    }

    pub fn get(&self, path: &str) -> Option<Value> {
        let body = success(self.send("GET", path, "application/json", b"")).ok()?;
        serde_json::from_slice(&body).ok()
    }

    pub fn backup(&self, kind: &str) -> Vec<u8> {
        let path = format!("/api/backup?backup_type={kind}");
        success(self.send("GET", &path, "application/json", b"")).unwrap()
    }

    pub fn restore(&self, backup: &[u8]) -> Result<Value, String> {
        let head = "--mt\r\nContent-Disposition: form-data; name=\"file\"; \
                    filename=\"backup.tar.gz\"\r\n\r\n";
        let body = [head.as_bytes(), backup, b"\r\n--mt--\r\n"].concat();
        let kind = "multipart/form-data; boundary=mt";
        let answer = self.send("POST", "/api/restore/upload", kind, &body);
        success(answer).map(|body| serde_json::from_slice(&body).unwrap())
    }

    // ---- 数据 ----

    /// 启动时的扫描会改 `updated_at`，它不算用户的数据。
    fn movies(&self, list: &str) -> Option<Vec<Value>> {
        let page = self.get(&format!("/api/{list}?limit=500"))?;
        let mut movies = page["movies"].as_array()?.clone();
        for movie in &mut movies {
            movie.as_object_mut()?.remove("updated_at");
        }
        Some(movies)
    }

    /// 用户能看到的全部数据，每次取都应当一样。
    pub fn library(&self) -> Value {
        until(SOON, "the library", || {
            let movies = self.movies("movies")?;
            let progress = movies.iter().map(|movie| {
                let progress = self.get(&format!("/api/progress/{}", movie["id"]))?;
                Some(progress["position"].clone())
            });
            Some(json!({
                "progress": progress.collect::<Option<Vec<_>>>()?,
                "favorites": self.movies("favorites")?,
                "categories": self.get("/api/categories")?,
                "library-settings": self.get("/api/library-settings")?,
                "movies": movies,
            }))
        })
    }

    pub fn assert_library(&self, expected: &Value, when: &str) {
        let differing = differing(&self.library(), expected);
        assert!(differing.is_empty(), "{when}: {differing:?} differ");
    }

    /// 看一段、收藏一部、建一个分类，返回之后的数据。
    pub fn change(&self, number: usize) -> Value {
        let before = self.library();
        let id = &before["movies"][number % EPISODES]["id"];
        let progress = json!({ "position": 100 + number, "duration": 1400 });
        let favorite = json!({ "tag": "favorite" });
        let category = json!({ "name": format!("分类 {number}") });
        for (path, body) in [
            (format!("/api/progress/{id}"), progress),
            (format!("/api/movies/{id}/tags"), favorite),
            ("/api/categories".to_owned(), category),
        ] {
            self.post(&path, &body).unwrap();
        }
        let after = self.library();
        let changed = ["categories", "favorites", "movies", "progress"];
        assert_eq!(differing(&after, &before), changed);
        after
    }

    // ---- 更新 ----

    pub fn update(&self, version: &str) {
        let body = json!({ "version": version });
        self.post("/api/update/perform", &body).unwrap();
    }

    pub fn status(&self) -> Option<Value> {
        self.get("/api/update/status")
    }

    /// 正在运行的版本。
    pub fn version(&self) -> Option<String> {
        let version = self.get("/api/version")?;
        let source = if version["version"] == BASE {
            "base"
        } else {
            "app-package"
        };
        assert_eq!(version["current_source"], source, "{version}");
        Some(text(&version["version"]).to_owned())
    }

    /// 等到 `version` 完全启动，且没有别的版本留下的进程。
    pub fn runs(&self, version: &str, within: Duration) {
        until(within, version, || {
            (self.version()? == version).then_some(())
        });
        let mut expected = MODULES.map(|id| format!("mod-{id}")).to_vec();
        expected.extend(["mt-gateway", "mt-host", "mt-host", "mt-storaged"].map(str::to_owned));
        expected.sort();
        until(SOON, "exactly one of each process", || {
            let mut names: Vec<_> = self.processes().into_values().collect();
            names.sort();
            (names == expected).then_some(())
        });
    }

    /// `version` 在运行，更新器也已经有了结果，返回它的状态。
    pub fn settles_on(&self, version: &str, within: Duration) -> Value {
        self.runs(version, within);
        until(TRIAL, "the updater", || {
            let status = self.status()?;
            let is_settled = ["idle", "success", "error"].contains(&text(&status["status"]));
            is_settled.then_some(status)
        })
    }

    pub fn pointer(&self, name: &str) -> String {
        let file = self.dir.join("data/releases").join(name);
        fs::read_to_string(file)
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    /// `status.json` 里的状态，不经过接口，更新途中也能马上读到。
    pub fn recorded_status(&self) -> String {
        let status = fs::read(self.dir.join("data/updates/status.json")).unwrap_or_default();
        let status: Value = serde_json::from_slice(&status).unwrap_or_default();
        status["status"].as_str().unwrap_or_default().to_owned()
    }

    /// 停住一个程序，好在它往下走之前断电。
    pub fn freeze(&self, program: &str) {
        let running = self.processes().into_iter();
        let found = running.filter(|(_, name)| name == program);
        let found: Vec<_> = found.map(|(id, _)| id).collect();
        signal("-STOP", &found);
    }

    pub fn release_dir(&self, version: &str) -> PathBuf {
        self.dir.join("data/releases").join(version)
    }

    /// 直接改回 `version`。等新版本确认之后再回滚要两分钟，反复做的演练用不起。
    pub fn put_back(&mut self, version: &str) {
        self.stop();
        for (name, text) in [("current", version), ("starting", &format!("{version} ok"))] {
            fs::write(self.release_dir(name), format!("{text}\n")).unwrap();
        }
        self.start();
        self.runs(version, SOON);
    }

    /// 换掉 GitHub 上的版本。更新器启动时读取录制，所以要重启它。
    pub fn publish(&self, published: &[Package]) {
        publish(&self.dir, published);
        self.post("/api/modules/updater/restart", &json!({}))
            .unwrap();
        until(SOON, "the updater", || self.status());
    }

    pub fn assert_docker_untouched(&self) {
        assert!(!self.dir.join("docker-calls").exists());
    }
}

fn differing(one: &Value, other: &Value) -> Vec<String> {
    let names = one.as_object().unwrap().keys();
    let mut names: Vec<_> = names
        .filter(|name| one[*name] != other[*name])
        .cloned()
        .collect();
    names.sort();
    names
}

fn publish(dir: &Path, published: &[Package]) {
    let site = Site::default();
    for package in published {
        site.publish(package);
    }
    site.record(&dir.join("tape"));
}

fn start(dir: &Path, port: u16) -> Child {
    let output = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join("output"))
        .unwrap();
    Command::new(dir.join("image/base/bin/mt-host"))
        .env_clear()
        // 这里只有假的 `docker`。
        .env("PATH", dir.join("bin"))
        .env("MEDIATREE_BASE_DIR", dir.join("image/base"))
        .env("DATA_DIR", dir.join("data"))
        .env("MEDIA_ROOT", dir.join("media"))
        .env("MT_RUN_ROOT", dir.join("run"))
        .env("MT_LISTEN", format!("127.0.0.1:{port}"))
        .env("MT_NET_REPLAY_DIR", dir.join("tape"))
        .stdin(Stdio::null())
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .spawn()
        .unwrap()
}

/// 还活着的进程的父进程和程序名。
fn process(id: u32) -> Option<(u32, String)> {
    let stat = fs::read_to_string(format!("/proc/{id}/stat")).ok()?;
    let (name, fields) = stat.split_once('(')?.1.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();
    let has_ended = fields.next()? == "Z";
    let parent = fields.next()?.parse().ok()?;
    (!has_ended).then(|| (parent, name.to_owned()))
}

fn signal(signal: &str, processes: &[u32]) {
    let processes = processes.iter().map(u32::to_string);
    // 有的进程可能刚好结束，这时 `kill` 会报错。
    let mut kill = Command::new("/usr/bin/kill");
    let _ = kill
        .arg(signal)
        .args(processes)
        .stderr(Stdio::null())
        .status();
}

fn success(answer: Option<(u16, Vec<u8>)>) -> Result<Vec<u8>, String> {
    match answer {
        Some((200, body)) => Ok(body),
        Some((status, body)) => Err(format!("{status} {}", String::from_utf8_lossy(&body))),
        None => Err("no answer".to_owned()),
    }
}

pub fn until<T>(limit: Duration, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(started.elapsed() < limit, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
