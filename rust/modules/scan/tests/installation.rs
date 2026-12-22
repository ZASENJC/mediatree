//! Scan and watcher in a real installation: `mt-host`, `mt-storaged`, `mt-gateway` and modules.
//!
//! Ignored by default because the other programs have to be built first:
//! `cargo build -p host -p storaged -p gateway -p catalog -p user-state -p metadata -p watcher
//! -p scan --bins`, then `cargo test -p scan --test installation -- --ignored`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const PATIENCE: Duration = Duration::from_secs(60);
/// Longer than the watcher needs to notice something and have it scanned.
const A_WHILE: Duration = Duration::from_secs(8);
const MODULES: [&str; 5] = ["catalog", "user-state", "metadata", "scan", "watcher"];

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
            let output = fs::read_to_string(self.dir.join("output"));
            println!("{}", output.unwrap_or_default());
        }
        self.stop();
    }
}

fn install(program: &str, to: &Path) {
    let built = Path::new(env!("CARGO_BIN_EXE_mod-scan")).with_file_name(program);
    fs::create_dir_all(to).unwrap();
    fs::copy(&built, to.join(program))
        .unwrap_or_else(|error| panic!("build {} first: {error}", built.display()));
}

fn start_host(dir: &Path, port: u16) -> Child {
    let mut output = fs::File::options();
    let output = output.create(true).append(true).open(dir.join("output"));
    Command::new(dir.join("app/bin/mt-host"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("MEDIATREE_BASE_DIR", dir.join("app"))
        .env("DATA_DIR", dir.join("data"))
        .env("MEDIA_ROOT", dir.join("media"))
        .env("MT_RUN_ROOT", dir.join("run"))
        .env("PORT", port.to_string())
        .env("FILE_WATCHER_FORCE_POLLING", "1")
        .env("FILE_WATCHER_POLL_DELAY_MS", "200")
        .stdin(Stdio::null())
        .stderr(output.unwrap())
        .spawn()
        .unwrap()
}

fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(started.elapsed() < PATIENCE, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Installation {
    fn new() -> Self {
        // Sockets are not accepted below a directory that a group may write to.
        let private = fs::Permissions::from_mode(0o700);
        let mut temporary = tempfile::Builder::new();
        let temporary = temporary.permissions(private).tempdir_in("/tmp").unwrap();
        let dir = temporary.path().to_path_buf();
        let app = dir.join("app");
        for program in ["mt-host", "mt-storaged", "mt-gateway"] {
            install(program, &app.join("bin"));
        }
        for id in MODULES {
            let module = app.join("modules").join(id);
            install(&format!("mod-{id}"), &module.join("bin"));
            let manifest = format!("{}/../{id}/module.json", env!("CARGO_MANIFEST_DIR"));
            fs::copy(manifest, module.join("module.json")).unwrap();
        }
        fs::write(app.join("VERSION"), "1.2.00\n").unwrap();
        fs::create_dir_all(app.join("frontend/dist")).unwrap();
        fs::write(app.join("frontend/dist/index.html"), "<html></html>").unwrap();
        fs::create_dir(dir.join("data")).unwrap();
        fs::create_dir(dir.join("media")).unwrap();
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        Self {
            host: start_host(&dir, port),
            dir,
            port,
            token: String::new(),
            _temporary: temporary,
        }
    }

    fn stop(&mut self) {
        let pid = self.host.id().to_string();
        let _ = Command::new("kill").arg(pid).status();
        let _ = self.host.wait();
    }

    /// `None` when nobody answers, or not with success.
    fn request(&self, method: &str, path: &str, body: &Value) -> Option<Value> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).ok()?;
        stream.set_read_timeout(Some(PATIENCE)).ok()?;
        let body = body.to_string();
        write!(
            stream,
            "{method} {path} HTTP/1.0\r\nhost: localhost\r\nauthorization: Bearer {}\r\n\
             content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            self.token,
            body.len()
        )
        .ok()?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).ok()?;
        let (head, body) = answer.split_once("\r\n\r\n")?;
        let is_success = head.split(' ').nth(1) == Some("200");
        is_success.then(|| serde_json::from_str(body).unwrap())
    }

    fn get(&self, path: &str) -> Value {
        until(path, || self.request("GET", path, &Value::Null))
    }

    fn post(&self, path: &str, body: &Value) -> Value {
        until(path, || self.request("POST", path, body))
    }

    fn media(&self, name: &str) -> PathBuf {
        self.dir.join("media").join(name)
    }

    fn write(&self, name: &str, size: usize) {
        fs::create_dir_all(self.media(name).parent().unwrap()).unwrap();
        fs::write(self.media(name), vec![0; size]).unwrap();
    }

    fn rename(&self, from: &str, to: &str) {
        fs::rename(self.media(from), self.media(to)).unwrap();
    }

    /// The ids by file, as the pages get them.
    fn movies(&self, list: &str) -> BTreeMap<String, i64> {
        let page = self.get(&format!("/api/{list}?limit=500"));
        let media = format!("{}/", self.dir.join("media").display());
        let movies = page["movies"].as_array().unwrap().iter();
        movies
            .map(|movie| {
                let path = movie["path"].as_str().unwrap();
                let name = path.strip_prefix(&media).unwrap().to_owned();
                (name, movie["id"].as_i64().unwrap())
            })
            .collect()
    }

    fn position(&self, movie: i64) -> f64 {
        let progress = self.get(&format!("/api/progress/{movie}"));
        progress["position"].as_f64().unwrap()
    }

    /// Asks for a scan and returns the library's state when it has ended.
    fn scan(&self, library: &str) -> Value {
        let root = self.media(library).display().to_string();
        let started = self.get(&format!("/api/scan?media_root={root}"));
        let task = &started["roots"][0]["task_id"];
        until("the scan ends", || {
            let tasks = self.get("/api/tasks?kind=scan&limit=200");
            let mut tasks = tasks["tasks"].as_array().unwrap().iter();
            let state = tasks.find(|found| found["id"] == *task)?["state"].clone();
            (state == "done").then_some(())
        });
        self.get(&format!("/api/scan/status?media_root={root}"))
    }
}

#[test]
#[ignore = "needs the programs of the other packages"]
fn a_library_keeps_its_history() {
    let mut home = Installation::new();
    let account = json!({ "username": "admin", "password": "a-test-password" });
    let token = home.post("/api/auth/setup", &account)["token"].clone();
    home.token = token.as_str().unwrap().to_owned();

    for episode in 1..=30 {
        home.write(&format!("anime/Show/{episode:02}.mkv"), episode);
    }
    // Films that are links to another disk.
    let disk = home.dir.join("disk");
    fs::create_dir(&disk).unwrap();
    fs::create_dir_all(home.media("anime/Films")).unwrap();
    for film in 1..=30 {
        let name = format!("{film:02}.mkv");
        fs::write(disk.join(&name), vec![0; 100 + film]).unwrap();
        symlink(disk.join(&name), home.media("anime/Films").join(&name)).unwrap();
    }
    let library = json!({ "media_root": home.media("anime"), "scraper": "none", "enabled": true });
    home.post("/api/setup/save", &json!({ "libraries": [library] }));
    let all = |home: &Installation, count| {
        let movies = home.movies("movies");
        (movies.len() == count).then_some(movies)
    };
    let mut expected = until("the first scan", || all(&home, 60));

    let (watched, favorite) = (expected["anime/Show/01.mkv"], expected["anime/Show/02.mkv"]);
    let progress = json!({ "position": 321.5, "duration": 1400.0 });
    home.post(&format!("/api/progress/{watched}"), &progress);
    let tag = json!({ "tag": "favorite" });
    home.post(&format!("/api/movies/{favorite}/tags"), &tag);
    let check = |home: &Installation, expected: &BTreeMap<String, i64>| {
        assert_eq!(home.movies("movies"), *expected);
        assert!((home.position(watched) - 321.5).abs() < 0.001);
        let favorites = home.movies("favorites");
        assert_eq!(favorites.into_values().collect::<Vec<_>>(), [favorite]);
    };
    check(&home, &expected);

    // DIFF-111: the watched file gets another name, then every file another folder. The
    // watcher asks for these scans.
    home.rename("anime/Show/01.mkv", "anime/Show/99.mkv");
    expected.remove("anime/Show/01.mkv").unwrap();
    expected.insert("anime/Show/99.mkv".to_owned(), watched);
    until("the new name", || {
        home.movies("movies").remove("anime/Show/99.mkv")
    });
    check(&home, &expected);
    home.rename("anime/Show", "anime/Series");
    expected = expected
        .into_iter()
        .map(|(name, id)| (name.replace("anime/Show/", "anime/Series/"), id))
        .collect();
    until("the new folder", || {
        home.movies("movies").remove("anime/Series/99.mkv")
    });
    check(&home, &expected);

    // DIFF-110: the other disk goes away and comes back.
    let parked = home.dir.join("parked");
    fs::rename(&disk, &parked).unwrap();
    std::thread::sleep(A_WHILE);
    for _ in 0..2 {
        let status = home.scan("anime");
        let reason = status["cleanup_skipped"].as_str().unwrap_or_default();
        assert!(
            reason.contains("里的链接打不开，原有的 30 部影片"),
            "{status}"
        );
        check(&home, &expected);
    }
    fs::rename(&parked, &disk).unwrap();
    assert_eq!(home.scan("anime")["cleanup_skipped"], Value::Null);
    check(&home, &expected);

    expected.remove("anime/Series/30.mkv").unwrap();
    fs::remove_file(home.media("anime/Series/30.mkv")).unwrap();
    until("the file is gone", || all(&home, 59));
    check(&home, &expected);

    // The disk goes away: first its mount point is empty, then even that is missing.
    fs::rename(home.media("anime"), &parked).unwrap();
    fs::create_dir(home.media("anime")).unwrap();
    std::thread::sleep(A_WHILE);
    let status = home.scan("anime");
    assert!(status["cleanup_skipped"].is_string(), "{status}");
    check(&home, &expected);
    fs::remove_dir(home.media("anime")).unwrap();
    std::thread::sleep(A_WHILE);
    check(&home, &expected);

    // The server restarts meanwhile, which scans every library.
    home.stop();
    home.host = start_host(&home.dir, home.port);
    std::thread::sleep(A_WHILE);
    check(&home, &expected);

    fs::rename(&parked, home.media("anime")).unwrap();
    home.write("anime/Series/31.mkv", 31);
    expected.insert(
        "anime/Series/31.mkv".to_owned(),
        until("the disk is back", || {
            home.movies("movies").remove("anime/Series/31.mkv")
        }),
    );
    assert_eq!(home.scan("anime")["cleanup_skipped"], Value::Null);
    check(&home, &expected);

    // A folder nobody has registered becomes a library by itself.
    home.write("movies/Film (2019)/film.mkv", 1);
    until("the new library", || all(&home, 61));
    let settings = home.get("/api/library-settings");
    assert!(settings.to_string().contains("/media/movies"), "{settings}");
}
