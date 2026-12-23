//! The real `mt-host`, `mt-storaged`, `mt-gateway`, `mod-catalog` and `mod-playback` as one
//! installation.
//!
//! Ignored by default because the other programs have to be built first:
//! `cargo build -p host -p storaged -p gateway -p catalog -p playback --bins`, then
//! `cargo test -p host --test end_to_end an_installation -- --ignored`. The test whose name
//! starts with `a_container` also needs an image built from `Dockerfile.rust`:
//! `mediatree:rust-dev`, or what `MT_E2E_IMAGE` names.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use host::hotswap::process::internal_call;
use host::RootKey;
use serde_json::{json, Value};

const SOON: Duration = Duration::from_secs(10);
const CATALOG: &str = "/api/folders";

struct Installation {
    host: Child,
    dir: PathBuf,
    port: u16,
    token: String,
    _temporary: tempfile::TempDir,
}

impl Drop for Installation {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let output = std::fs::read_to_string(self.dir.join("output"));
            println!("{}", output.unwrap_or_default());
            println!("{:?}", self.request("GET", CATALOG, ""));
        }
        let _ = self.host.kill();
        let _ = self.host.wait();
    }
}

fn install(program: &str, to: &Path) {
    let built = Path::new(env!("CARGO_BIN_EXE_mt-host")).with_file_name(program);
    std::fs::create_dir_all(to).expect("mkdir");
    std::fs::copy(&built, to.join(program))
        .unwrap_or_else(|error| panic!("build {} first: {error}", built.display()));
}

/// The programs built last, with a page of their own.
fn build(app: &Path, version: &str) {
    for program in ["mt-host", "mt-storaged", "mt-gateway"] {
        install(program, &app.join("bin"));
    }
    for id in ["catalog", "playback"] {
        let folder = app.join("modules").join(id);
        install(&format!("mod-{id}"), &folder.join("bin"));
        let modules = concat!(env!("CARGO_MANIFEST_DIR"), "/../../modules");
        let manifest = Path::new(modules).join(id).join("module.json");
        std::fs::copy(manifest, folder.join("module.json")).expect("manifest");
    }
    std::fs::write(app.join("VERSION"), format!("{version}\n")).expect("version");
    std::fs::create_dir_all(app.join("frontend/dist")).expect("mkdir");
    std::fs::write(app.join("frontend/dist/index.html"), "<html>home</html>").expect("page");
}

fn temporary() -> tempfile::TempDir {
    // Sockets are not accepted below a directory that a group may write to.
    let private = std::fs::Permissions::from_mode(0o700);
    let temporary = tempfile::Builder::new()
        .permissions(private)
        .tempdir_in("/tmp");
    temporary.expect("tempdir")
}

impl Installation {
    fn start() -> Self {
        let temporary = temporary();
        let app = temporary.path().join("app");
        build(&app, "1.2.00");
        Self::run(temporary, &app)
    }

    fn run(temporary: tempfile::TempDir, app: &Path) -> Self {
        let dir = temporary.path().to_path_buf();
        for name in ["data", "media"] {
            std::fs::create_dir_all(dir.join(name)).expect("mkdir");
        }
        let free = TcpListener::bind("127.0.0.1:0").expect("port");
        let port = free.local_addr().expect("address").port();
        drop(free);
        let output = std::fs::File::create(dir.join("output")).expect("output");
        let host = Command::new(app.join("bin/mt-host"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("MEDIATREE_BASE_DIR", app)
            .env("DATA_DIR", dir.join("data"))
            .env("MEDIA_ROOT", dir.join("media"))
            .env("MT_LISTEN", format!("127.0.0.1:{port}"))
            .env("MT_NET_REPLAY_DIR", dir.join("no-recordings"))
            .stdin(Stdio::null())
            .stderr(output)
            .spawn()
            .expect("mt-host");
        Self {
            host,
            dir,
            port,
            token: String::new(),
            _temporary: temporary,
        }
    }

    fn open(&self, method: &str, path: &str, body: &str, version: &str) -> Option<TcpStream> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).ok()?;
        stream.set_read_timeout(Some(SOON)).ok()?;
        write!(
            stream,
            "{method} {path} HTTP/{version}\r\nhost: localhost\r\nauthorization: Bearer {}\r\n\
             content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            self.token,
            body.len()
        )
        .ok()?;
        Some(stream)
    }

    /// Status 0 when nobody answers.
    fn request(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        let mut answer = String::new();
        // Version 1.0 has neither chunks nor connections that stay open.
        if let Some(mut stream) = self.open(method, path, body, "1.0") {
            let _ = stream.read_to_string(&mut answer);
        }
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or_default();
        let status = head.split(' ').nth(1).and_then(|code| code.parse().ok());
        (status.unwrap_or(0), body.to_string())
    }

    fn get(&self, path: &str) -> u16 {
        self.request("GET", path, "").0
    }

    fn modules(&self) -> Vec<Value> {
        let (_, body) = self.request("GET", "/api/modules", "");
        let body: Value = serde_json::from_str(&body).unwrap_or_default();
        body["modules"].as_array().cloned().unwrap_or_default()
    }

    fn module(&self, id: &str) -> Value {
        let found = self.modules().into_iter().find(|module| module["id"] == id);
        found.unwrap_or_default()
    }

    fn set_up(&mut self) {
        until("healthy", || self.get("/api/health") == 200);
        let account = r#"{"username":"admin","password":"a-test-password"}"#;
        let (status, body) = self.request("POST", "/api/auth/setup", account);
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).expect("json");
        self.token = body["token"].as_str().expect("token").to_string();
    }

    /// The pid of a program the supervisor has started.
    fn pid(&self, program: &str) -> u32 {
        child_of(child_of(self.host.id(), "supervise"), program)
    }

    fn command(&self, id: &str, command: &str) {
        let (status, body) = self.request("POST", &format!("/api/modules/{id}/{command}"), "");
        assert_eq!(status, 200, "{body}");
    }
}

fn child_of(parent: u32, command: &str) -> u32 {
    let parent = parent.to_string();
    let arguments = ["-n", "-P", &parent, "-f", command];
    let found = Command::new("pgrep").args(arguments).output();
    let found = String::from_utf8(found.expect("pgrep").stdout).expect("pids");
    found.trim().parse().expect("one process")
}

fn kill(pid: u32) {
    let sent = Command::new("kill").args(["-9", &pid.to_string()]).status();
    assert!(sent.expect("kill").success());
}

/// Returns how long it took.
fn until(what: &str, mut check: impl FnMut() -> bool) -> Duration {
    let started = Instant::now();
    while !check() {
        assert!(started.elapsed() < SOON, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
    started.elapsed()
}

/// Only a build that can reach the network ignores `MT_NET_REPLAY_DIR`; in any other, the
/// programs that make requests refuse to start because the directory does not exist.
#[test]
#[ignore = "needs MT_E2E_APP, a directory from scripts/build-rust-app.sh"]
fn a_released_application_starts_and_can_reach_the_network() {
    let app = std::env::var_os("MT_E2E_APP").expect("MT_E2E_APP");
    let mut home = Installation::run(temporary(), Path::new(&app));
    home.set_up();
    let mut left = Vec::new();
    for _ in 0..60 {
        left = home.modules();
        assert!(left.iter().any(|module| module["id"] == "plugin-tmdb"));
        left.retain(|module| module["state"] != "ready");
        if left.is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("not ready: {left:?}");
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn an_installation_survives_the_loss_of_its_parts() {
    let mut home = Installation::start();
    home.set_up();
    assert_eq!(home.request("GET", "/", "").1, "<html>home</html>");
    until("the catalog", || home.get(CATALOG) == 200);

    let events = home.open("GET", "/api/events", "", "1.1").expect("events");
    a_killed_module_is_answered_for_and_replaced(&home);
    a_module_that_keeps_dying_is_given_up_until_it_is_enabled(&home);
    an_unfinished_restore_is_undone_at_once(&home);
    a_film_plays_on_while_other_modules_are_replaced(&home);
    a_restart_of_the_gateway_is_answered(&home);
    the_page_heard_of_it_until_the_gateway_went(events);

    let programs = ["mt-storaged", "mt-gateway", "mod-catalog"].map(|program| home.pid(program));
    let asked = Instant::now();
    let sent = Command::new("kill")
        .arg(home.host.id().to_string())
        .status();
    assert!(sent.expect("kill").success());
    let status = home.host.wait().expect("wait");
    assert!(status.success(), "{status}");
    assert!(asked.elapsed() < Duration::from_secs(9));
    for pid in programs {
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "{pid} is left"
        );
    }
}

#[test]
#[ignore = "needs the programs of the other packages, and more than a minute"]
fn an_update_that_has_worked_is_kept_when_it_crashes_later() {
    let temporary = temporary();
    let app = temporary.path().join("app");
    build(&app, "1.2.00");
    let releases = temporary.path().join("data/releases");
    let package = releases.join("1.3.00");
    build(&package, "1.3.00");
    let platform = match std::env::consts::ARCH {
        "aarch64" => "linux-arm64",
        _ => "linux-amd64",
    };
    let manifest = json!({ "base_api": 2, "platform": platform }).to_string();
    std::fs::write(package.join("manifest.json"), manifest).expect("manifest");
    std::fs::write(releases.join("current"), "1.3.00\n").expect("pointer");
    let home = Installation::run(temporary, &app);
    let version = || {
        let (_, body) = home.request("GET", "/api/version", "");
        let body: Value = serde_json::from_str(&body).unwrap_or_default();
        (body["version"].clone(), body["current_source"].clone())
    };
    let package = (json!("1.3.00"), json!("app-package"));
    until("the new version", || version() == package);
    let record = || std::fs::read_to_string(releases.join("starting")).unwrap_or_default();
    assert!(record().starts_with("1.3.00 1"));
    let started = Instant::now();
    while record() != "1.3.00 ok\n" {
        assert!(started.elapsed() < Duration::from_secs(75), "{}", record());
        std::thread::sleep(Duration::from_millis(200));
    }
    for _ in 0..4 {
        kill(child_of(home.host.id(), "supervise"));
        until("the version to stop", || version() != package);
        until("the same version again", || version() == package);
    }
    assert_eq!(record(), "1.3.00 ok\n");
    assert!(!releases.join("failed").exists());
}

fn a_killed_module_is_answered_for_and_replaced(home: &Installation) {
    let others = [home.pid("mt-storaged"), home.pid("mt-gateway")];
    kill(home.pid("mod-catalog"));
    let noticed = until("unavailable", || home.get(CATALOG) == 503);
    assert!(noticed < Duration::from_secs(1), "{noticed:?}");
    let (_, body) = home.request("GET", CATALOG, "");
    let body: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(body["code"], "module_unavailable");
    assert_eq!(body["module"], "catalog");
    for path in ["/", "/api/health", "/api/version", "/api/tasks"] {
        assert_eq!(home.get(path), 200, "{path}");
    }
    until("available again", || home.get(CATALOG) == 200);
    assert_eq!(home.module("catalog")["generation"], 2);
    assert_eq!([home.pid("mt-storaged"), home.pid("mt-gateway")], others);
}

fn a_module_that_keeps_dying_is_given_up_until_it_is_enabled(home: &Installation) {
    // One failure is on record already.
    for failures in 2..=5 {
        kill(home.pid("mod-catalog"));
        let state = if failures < 5 {
            "crashloop"
        } else {
            "disabled"
        };
        until(state, || home.module("catalog")["state"] == state);
        if failures < 5 {
            home.command("catalog", "enable");
            until("ready", || home.module("catalog")["state"] == "ready");
        }
    }
    assert_eq!(home.module("catalog")["needs_operator"], true);
    assert_eq!(home.get(CATALOG), 503);
    home.command("catalog", "enable");
    until("available again", || home.get(CATALOG) == 200);
}

fn a_film_plays_on_while_other_modules_are_replaced(home: &Installation) {
    // Far more than the buffers on the way hold, and without a repeating pattern.
    let film: Vec<u8> = (0..8_000_000_u32)
        .flat_map(|word| word.wrapping_mul(2_654_435_761).to_be_bytes())
        .collect();
    std::fs::write(home.dir.join("media/film.mp4"), &film).expect("film");
    let player = home.pid("mod-playback");
    let mut stream = home
        .open("GET", "/api/media/film.mp4", "", "1.0")
        .expect("stream");
    let mut played = vec![0; 100_000];
    stream.read_exact(&mut played).expect("the beginning");

    let generation = home.module("catalog")["generation"].as_u64();
    kill(home.pid("mod-catalog"));
    kill(home.pid("mt-storaged"));
    until("unavailable", || home.get(CATALOG) == 503);
    until("available again", || home.get(CATALOG) == 200);
    home.command("catalog", "restart");
    until("restarted", || {
        let catalog = home.module("catalog");
        catalog["state"] == "ready" && catalog["generation"].as_u64() == generation.map(|n| n + 2)
    });

    stream.read_to_end(&mut played).expect("the rest");
    let head = played.windows(4).position(|bytes| bytes == b"\r\n\r\n");
    let head = head.expect("head") + 4;
    assert!(
        played.starts_with(b"HTTP/1.") && played[..head].windows(5).any(|part| part == b" 200 ")
    );
    assert!(played[head..] == film, "{} bytes", played.len() - head);
    assert_eq!(home.pid("mod-playback"), player);
}

fn an_unfinished_restore_is_undone_at_once(home: &Installation) {
    let data = home.dir.join("data");
    let storaged = home.pid("mt-storaged");
    let others = [home.pid("mod-catalog"), home.pid("mt-gateway")];
    snapshot(storaged);
    // What a restore leaves behind that was cut off after it had begun to write.
    std::fs::rename(
        data.join("backups/before.db"),
        data.join("browser.db.restore-undo"),
    )
    .expect("rename");
    kill(storaged);
    let mut reasons = Vec::new();
    until("restored", || {
        let module = home.module("storaged");
        reasons.extend(module["last_error"].as_str().map(str::to_string));
        module["state"] == "ready" && module["generation"] == 2
    });
    assert!(reasons
        .iter()
        .all(|reason| reason.starts_with("正在恢复数据")));
    assert!(!data.join("browser.db.restore-undo").exists());
    assert_eq!([home.pid("mod-catalog"), home.pid("mt-gateway")], others);
    assert_eq!(home.get(CATALOG), 200);
}

/// Asks `storaged` for a snapshot in the name of the backup module.
fn snapshot(storaged: u32) {
    let environment = std::fs::read(format!("/proc/{storaged}/environ")).expect("environment");
    let variable = |name: &[u8]| {
        let mut entries = environment.split(|byte| *byte == 0);
        let found = entries.find_map(|entry| entry.strip_prefix(name)?.strip_prefix(b"="));
        found.expect("variable")
    };
    let key = variable(b"MT_INTERNAL_ROOT");
    let socket = std::str::from_utf8(variable(b"MT_SOCKET")).expect("path");
    let digit = |byte: u8| u8::try_from((byte as char).to_digit(16).expect("hex")).expect("digit");
    let key = std::array::from_fn(|i| digit(key[2 * i]) << 4 | digit(key[2 * i + 1]));
    let token = RootKey::from_bytes(key).token("backup", 1);
    let body = json!({ "args": { "dest": "backups/before.db" } }).to_string();
    let answer = tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(internal_call(
            Path::new(socket),
            "POST",
            "/cmd/admin.snapshot",
            Some("backup@1"),
            &token,
            Some(&body),
            SOON,
        ))
        .expect("answer");
    assert!(answer.is_success(), "{}", answer.status);
}

fn a_restart_of_the_gateway_is_answered(home: &Installation) {
    let before = home.pid("mt-gateway");
    home.command("gateway", "restart");
    until("the new gateway", || {
        home.module("gateway")["generation"] == 2 && home.get(CATALOG) == 200
    });
    assert_ne!(home.pid("mt-gateway"), before);
}

fn the_page_heard_of_it_until_the_gateway_went(events: TcpStream) {
    let mut text = String::new();
    for line in BufReader::new(events).lines() {
        let Ok(line) = line else { break };
        text += &line;
    }
    for heard in [
        r#""module":"catalog","from":"ready","to":"crashloop""#,
        r#""to":"disabled""#,
        "正在恢复数据",
    ] {
        assert!(text.contains(heard), "{heard} is missing in {text}");
    }
}

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        docker(&["rm", "-f", "-v", &self.0]);
    }
}

fn docker(arguments: &[&str]) -> String {
    let output = Command::new("docker").args(arguments).output();
    let output = output.expect("docker");
    let text = [output.stdout, output.stderr].concat();
    String::from_utf8_lossy(&text).into_owned()
}

/// In the image, `/run/mediatree` belongs to root and is open to everybody, because the user
/// is only known when the container starts.
#[test]
#[ignore = "needs docker"]
fn a_container_starts_every_module_as_any_user() {
    let image = std::env::var("MT_E2E_IMAGE").unwrap_or_else(|_| "mediatree:rust-dev".into());
    let known = Command::new("docker")
        .args(["image", "inspect", &image])
        .output();
    if !known.is_ok_and(|known| known.status.success()) {
        eprintln!("skipped: there is no image {image}");
        return;
    }
    let temporary = temporary();
    let app = temporary.path().join("app");
    build(&app, "1.2.00");
    let app = app.display();
    for user in ["1234", "0"] {
        let container = Container(format!("mt-e2e-{}-{user}", std::process::id()));
        let name = &container.0;
        let arguments = format!(
            "run -d --pull=never --network=none --name {name} -u {user}:{user} \
             --tmpfs /app/data:mode=1777 -e DATA_DIR=/app/data -e MT_NET_REPLAY_DIR=/none \
             -v {app}:/opt/mediatree/base:ro {image} /opt/mediatree/base/bin/mt-host"
        );
        let started = docker(&arguments.split(' ').collect::<Vec<_>>());
        for id in ["storaged", "catalog", "playback", "gateway"] {
            let ready = format!("{id}@1：starting → ready");
            let deadline = Instant::now() + 3 * SOON;
            while !docker(&["logs", name]).contains(&ready) {
                let log = docker(&["logs", "--tail", "20", name]);
                assert!(Instant::now() < deadline, "{user}: {id}\n{started}{log}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}
