//! What a user is told while `browser.db` is damaged.
//!
//! The last test runs the real programs and is ignored by default, because they have to be
//! built first: `cargo build -p host -p storaged -p gateway -p catalog -p scan -p backup --bins`,
//! then `cargo test -p gateway --test damaged_database -- --ignored`.
mod support;

use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use support::binary::Binary;
use support::host::StubHost;
use support::{basic_header, call, eventually, password_hash, Answer, MockModule, Reply, TempDir};

const PASSWORD: &str = "correct horse battery";
const GENERIC: &str = r#"{"detail":"Internal Server Error"}"#;

fn explained() -> Value {
    json!({ "detail": "数据库已损坏，请在设置的备份里用备份恢复", "code": "database_damaged" })
}

fn unhealthy() -> Value {
    let mut body = explained();
    body["status"] = "error".into();
    body["checks"] = json!({ "database": false, "data_dir_writable": true });
    body
}

/// The shipped gateway with a stub host, a stub storaged and stub modules.
struct Stack {
    dir: TempDir,
    host: StubHost,
    binary: Binary,
    /// What storaged says about the file it has opened.
    damaged: Arc<AtomicBool>,
}

impl Stack {
    async fn start(damaged: bool) -> Self {
        let dir = TempDir::new("damaged");
        let host = StubHost::start(dir.path(), "configured");
        host.configure(|stored| {
            stored.user = "admin".into();
            stored.hash = password_hash(PASSWORD);
        });
        let damaged = Arc::new(AtomicBool::new(damaged));
        let state = Arc::clone(&damaged);
        let ready = move |_: &support::Received| {
            let body = json!({ "ok": true, "damaged": state.load(Ordering::SeqCst) });
            Reply::json(&body.to_string())
        };
        let storaged = MockModule::start_with(dir.path(), "storaged", Arc::new(ready)).await;
        let extra = [("MT_STORAGED_SOCKET", storaged.socket.to_str().unwrap())];
        let binary = Binary::start(dir.path(), &host, &extra).await;
        binary.ready(dir.path()).await;
        Self {
            dir,
            host,
            binary,
            damaged,
        }
    }

    async fn module(&self, id: &str, reply: Reply) {
        let module = MockModule::start(self.dir.path(), id, reply).await;
        self.host.publish(id, 1, "ready", &module.socket);
    }

    async fn get(&self, path: &str) -> Answer {
        let authorization = basic_header("admin", PASSWORD);
        let headers = [("authorization", authorization.as_str())];
        call(self.binary.port, "GET", path, &headers, "").await
    }

    async fn assert_answer(&self, path: &str, status: u16, body: &Value) {
        let answer = self.get(path).await;
        assert_eq!((answer.status, &answer.json()), (status, body), "{path}");
    }
}

fn marked() -> Reply {
    let mut reply = Reply::status(500, GENERIC);
    let header = ("x-mt-database-damaged".to_owned(), "1".to_owned());
    reply.headers.push(header);
    reply
}

/// DIFF-145: storaged reports the damage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_damaged_before_the_start_explains_every_failure_it_causes() {
    let stack = Stack::start(true).await;
    let own = json!({ "detail": "数据库已损坏，无法备份。请先用以前的备份恢复，已有的备份都还在" });
    let missing = json!({ "detail": "TMDB not configured" });
    stack.module("catalog", Reply::status(500, GENERIC)).await;
    stack
        .module("backup", Reply::status(500, &own.to_string()))
        .await;
    stack
        .module("metadata", Reply::status(503, &missing.to_string()))
        .await;
    eventually("the modules", || async {
        stack.get("/api/release-dates/1").await.json() == missing
    })
    .await;

    let health = call(stack.binary.port, "GET", "/api/health", &[], "").await;
    assert_eq!((health.status, health.json()), (503, unhealthy()));
    stack.assert_answer("/api/folders", 503, &explained()).await;
    // Nobody answers for this one. Its module may be down because of the damage.
    stack.assert_answer("/api/cover/1", 503, &explained()).await;
    stack.assert_answer("/api/backup", 500, &own).await;
    let updater = stack.get("/api/update/check").await;
    assert_eq!(updater.json()["code"], "module_unavailable");
    let page = call(stack.binary.port, "GET", "/api/auth/status", &[], "").await;
    assert_eq!(page.status, 200);

    // Any other failure stays what it is.
    stack.damaged.store(false, Ordering::SeqCst);
    assert_eq!(stack.get("/api/health").await.status, 200);
    let generic = serde_json::from_str(GENERIC).unwrap();
    stack.assert_answer("/api/folders", 500, &generic).await;
    let cover = stack.get("/api/cover/1").await;
    assert_eq!(cover.json()["code"], "module_unavailable");
}

/// DIFF-145: a module reports damage that storaged has not seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn damage_met_by_a_module_is_remembered_until_a_restore() {
    let stack = Stack::start(false).await;
    stack.module("catalog", marked()).await;
    let mut late = marked();
    late.delay_ms = 1500;
    stack.module("artwork", late).await;
    assert_eq!(stack.get("/api/health").await.status, 200);

    eventually("the module", || async {
        stack.get("/api/folders").await.json() == explained()
    })
    .await;
    let answer = stack.get("/api/folders").await;
    assert_eq!(answer.status, 503);
    assert!(!answer.head.contains("x-mt-"), "{}", answer.head);
    stack.assert_answer("/api/health", 503, &unhealthy()).await;

    let restore = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        stack.host.database_restored();
        eventually("health", || async {
            stack.get("/api/health").await.status == 200
        })
        .await;
    };
    let (failed, ()) = tokio::join!(stack.get("/api/cover/1"), restore);
    assert_eq!(failed.json(), explained());
    // That request had read the file from before the restore.
    assert_eq!(stack.get("/api/health").await.status, 200);

    stack.assert_answer("/api/folders", 503, &explained()).await;
    assert_eq!(stack.get("/api/health").await.status, 503);
}

// ---- the real programs ----

struct Installation {
    host: tokio::process::Child,
    dir: PathBuf,
    port: u16,
    session: String,
}

fn install(app: &Path) {
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules");
    let copy = |program: &str, to: PathBuf| {
        let built = Path::new(env!("CARGO_BIN_EXE_mt-gateway")).with_file_name(program);
        std::fs::create_dir_all(&to).unwrap();
        std::fs::copy(&built, to.join(program))
            .unwrap_or_else(|error| panic!("build {} first: {error}", built.display()));
    };
    for program in ["mt-host", "mt-storaged", "mt-gateway"] {
        copy(program, app.join("bin"));
    }
    for id in ["catalog", "scan", "backup"] {
        let folder = app.join("modules").join(id);
        copy(&format!("mod-{id}"), folder.join("bin"));
        let manifest = modules.join(id).join("module.json");
        std::fs::copy(manifest, folder.join("module.json")).unwrap();
    }
    std::fs::write(app.join("VERSION"), "1.2.00\n").unwrap();
}

impl Installation {
    fn run(dir: &Path) -> tokio::process::Child {
        let output = std::fs::File::create(dir.join("output")).unwrap();
        let port = std::fs::read_to_string(dir.join("port")).unwrap();
        tokio::process::Command::new(dir.join("app/bin/mt-host"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("MEDIATREE_BASE_DIR", dir.join("app"))
            .env("DATA_DIR", dir.join("data"))
            .env("MEDIA_ROOT", dir.join("media"))
            .env("MT_LISTEN", format!("127.0.0.1:{port}"))
            .env("MT_RUN_ROOT", dir.join("run"))
            .env("MT_NET_REPLAY_DIR", dir.join("no-recordings"))
            .stdin(Stdio::null())
            .stderr(output)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    async fn start(dir: &Path) -> Self {
        // Sockets are not accepted below a directory that a group may write to.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        install(&dir.join("app"));
        for index in 0..200 {
            let show = dir.join(format!("media/Show {index:03}"));
            std::fs::create_dir_all(&show).unwrap();
            std::fs::write(show.join("S01E01.mkv"), "film").unwrap();
        }
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        std::fs::write(dir.join("port"), port.to_string()).unwrap();
        let mut home = Self {
            host: Self::run(dir),
            dir: dir.to_owned(),
            port,
            session: String::new(),
        };
        home.listening().await;
        let account = json!({ "username": "admin", "password": PASSWORD });
        let created = home.ask("POST", "/api/auth/setup", &account).await;
        home.session = format!("Bearer {}", created.json()["token"].as_str().unwrap());
        home
    }

    async fn ask(&self, method: &str, path: &str, body: &Value) -> Answer {
        let headers = [("authorization", self.session.as_str())];
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        call(self.port, method, path, &headers, &body).await
    }

    async fn get(&self, path: &str) -> Answer {
        self.ask("GET", path, &Value::Null).await
    }

    async fn listening(&self) {
        for _ in 0..200 {
            if tokio::net::TcpStream::connect(("127.0.0.1", self.port))
                .await
                .is_ok()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "{}",
            std::fs::read_to_string(self.dir.join("output")).unwrap()
        );
    }

    async fn wait_for(&self, path: &str, status: u16) {
        for _ in 0..200 {
            if self.get(path).await.status == status {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let answer = self.get(path).await;
        panic!(
            "{path}: {} {}",
            answer.status,
            String::from_utf8_lossy(&answer.body)
        );
    }

    async fn stop(&mut self) {
        let pid = self.host.id().unwrap().to_string();
        let sent = std::process::Command::new("kill").arg(pid).status();
        assert!(sent.unwrap().success());
        self.host.wait().await.unwrap();
    }
}

/// Overwrite everything but the schema.
fn damage(data: &Path) {
    for (name, kept) in [("browser.db", 4096), ("browser.db-wal", 32)] {
        let file = std::fs::File::options().write(true).open(data.join(name));
        let Ok(file) = file else { continue };
        let size = file.metadata().unwrap().len();
        let garbage = vec![0xa5; size.saturating_sub(kept) as usize];
        file.write_all_at(&garbage, kept).unwrap();
    }
}

/// DIFF-145 with the real programs, damaged before the start and while running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the programs of the other packages"]
async fn an_installation_explains_the_damage_until_a_backup_is_restored() {
    const FILMS: &str = "/api/movies?limit=1";
    // Not asked for before the damage, so that nobody has these pages in memory.
    const FOLDERS: &str = "/api/folders";
    let dir = TempDir::new("installation");
    let mut home = Installation::start(dir.path()).await;
    let media = dir.path().join("media");
    let library = json!({ "media_root": media, "scraper": "none", "enabled": true });
    let libraries = json!({ "libraries": [library] });
    home.wait_for(FILMS, 200).await;
    let answer = home.ask("POST", "/api/setup/save", &libraries).await;
    assert_eq!(answer.status, 200);
    let films = || async { home.get(FILMS).await.json()["total"].as_u64() };
    eventually("the scan", || async { films().await == Some(200) }).await;
    home.wait_for("/api/backup", 200).await;
    let backup = home.get("/api/backup").await.body;
    let saved = dir.path().join("data/saved.db");
    std::fs::write(&saved, backup).unwrap();

    for running in [true, false] {
        if !running {
            home.stop().await;
        }
        damage(&dir.path().join("data"));
        if !running {
            home.host = Installation::run(dir.path());
            home.listening().await;
        }
        eventually("the explanation", || async {
            let answer = home.get(FOLDERS).await;
            answer.status == 503 && answer.json() == explained()
        })
        .await;
        let health = home.get("/api/health").await;
        assert_eq!((health.status, health.json()), (503, unhealthy()));

        home.wait_for("/api/backups", 200).await;
        let path = json!({ "path": saved });
        let restore = home.ask("POST", "/api/restore", &path).await;
        assert_eq!(restore.status, 200, "{}", restore.json());
        home.wait_for("/api/health", 200).await;
        let films = home.get(FILMS).await.json();
        assert_eq!(films["total"], 200, "running: {running}");
    }
    home.stop().await;
}
