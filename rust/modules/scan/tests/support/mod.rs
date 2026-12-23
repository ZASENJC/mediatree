//! `mod-scan` as its own process, the in-memory host, and a real `mt-storaged`.

#![allow(dead_code)]

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::Request;
use axum::response::Response;
use axum::Router;
use hmac::{Hmac, Mac as _};
use mt_store::{open_readonly, ReadGrant};
use sdk::context::ModulePaths;
use sdk::testkit::{ModuleProcess, TestWorld};
use sdk::{InternalClient, InternalToken, Task, TaskState};
use serde_json::{json, Value};
use sha2::Sha256;

const ROOT_KEY: [u8; 32] = [7; 32];

pub struct Rig {
    pub world: TestWorld,
    pub media: PathBuf,
    data: PathBuf,
    storaged: Mutex<Option<Child>>,
}

/// One row of `movies`, and the watch progress stored for its id.
#[derive(Debug, Clone, PartialEq)]
pub struct Movie {
    pub id: i64,
    pub path: String,
    /// In units of 100 ns.
    pub position: Option<i64>,
}

impl Rig {
    /// Both programs are up; the media directory is empty and no library is registered.
    pub async fn new() -> Self {
        let world = TestWorld::new("scan").await;
        let media = world.dir().join("media");
        fs::create_dir(&media).unwrap();
        Self::start(world, media)
    }

    pub async fn with_media(media: PathBuf) -> Self {
        Self::start(TestWorld::new("scan").await, media)
    }

    fn start(world: TestWorld, media: PathBuf) -> Self {
        let data = world.dir().join("data");
        fs::create_dir(&data).unwrap();
        let world = world.with_paths(ModulePaths {
            data_dir: Some(data.clone()),
            media_root: Some(media.clone()),
            db_path: Some(data.join("browser.db")),
            ..ModulePaths::default()
        });
        // Folder times are stored as local time.
        let world = world.with_env("TZ", "UTC");
        let rig = Self {
            world,
            media,
            data,
            storaged: Mutex::default(),
        };
        rig.start_storaged();
        rig.relay();
        rig
    }

    pub async fn spawn(&self, generation: u64) -> ModuleProcess {
        let mut module = self.world.spawn(env!("CARGO_BIN_EXE_mod-scan"), generation);
        module.wait_ready().await;
        module
    }

    /// Creates the folder of a library and registers it.
    pub async fn library(&self, name: &str) -> String {
        fs::create_dir_all(self.media.join(name)).unwrap();
        let root = self.path(name);
        let args = json!({ "media_root": root, "scraper": "auto", "enabled": 1 });
        self.command("catalog", "catalog.library_settings.save", args)
            .await;
        root
    }

    pub fn path(&self, name: &str) -> String {
        self.media.join(name).to_str().unwrap().to_owned()
    }

    pub fn touch(&self, name: &str) {
        self.write(name, 0);
    }

    pub fn write(&self, name: &str, size: usize) {
        let path = self.media.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0; size]).unwrap();
    }

    /// Sends a command without a lease as another module.
    pub async fn command(&self, module: &str, name: &str, args: Value) {
        let client = client(&self.real_socket(), &format!("{module}@1"));
        let body = json!({ "args": args });
        let answer = client.post_json(&format!("/cmd/{name}"), Some(body)).await;
        answer.unwrap_or_else(|error| panic!("{name}: {error}"));
    }

    /// Scans a library and returns the result of the task.
    pub async fn scan(&self, module: &ModuleProcess, root: &str) -> Value {
        module
            .get(&format!("/api/scan?wait=0&media_root={root}"))
            .await;
        let task = self.settled().await;
        assert_eq!(task.state, TaskState::Done, "{}", module.logs());
        task.result
    }

    /// What the last scan has recorded about the only library, and the backup of that.
    pub fn records(&self) -> [PathBuf; 2] {
        let files = fs::read_dir(self.data.join("scan")).unwrap();
        let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        files.sort_by_key(|file| file.to_str().unwrap().ends_with(".backup.json"));
        files.try_into().unwrap()
    }

    pub fn edit_record(&self, edit: impl FnOnce(&mut Value)) {
        let [path, _] = self.records();
        let mut record = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        edit(&mut record);
        fs::write(path, record.to_string()).unwrap();
    }

    /// Makes it look as if the missing files had been so for `days` more.
    pub fn wait(&self, days: i64) {
        self.edit_record(|record| {
            let missing = record["snapshot"]["missing_since"].as_object_mut();
            for since in missing.unwrap().values_mut() {
                *since = (since.as_i64().unwrap() - days * 24 * 3600).into();
            }
        });
    }

    pub fn remove_record(&self) {
        for record in self.records() {
            fs::remove_file(record).unwrap();
        }
    }

    pub async fn watch(&self, movie: &Movie, position: f64) {
        let args = json!({ "movie_id": movie.id, "position": position, "duration": 1000.0 });
        self.command("user-state", "user_state.save_progress_with_watched", args)
            .await;
    }

    pub fn movies(&self) -> Vec<Movie> {
        let grant = ReadGrant::all_tables(["movies", "user_data"]);
        let store = open_readonly(&self.data.join("browser.db"), grant).unwrap();
        let mut statement = store
            .connection()
            .prepare(
                "SELECT m.id, m.path, u.playback_position_ticks FROM movies m \
                 LEFT JOIN user_data u ON u.item_id = CAST(m.id AS TEXT) ORDER BY m.path",
            )
            .unwrap();
        let movies = statement.query_map([], |row| {
            Ok(Movie {
                id: row.get(0)?,
                path: row.get(1)?,
                position: row.get(2)?,
            })
        });
        movies.unwrap().map(Result::unwrap).collect()
    }

    /// Changes the database behind the back of `mt-storaged`.
    pub fn edit(&self, sql: &str) {
        let (db, _) = mt_store::open_and_migrate(&self.data.join("browser.db")).unwrap();
        db.execute_batch(sql).unwrap();
    }

    pub fn column(&self, sql: &str) -> Vec<String> {
        let grant = ReadGrant::all_tables(["movies", "user_data", "tags", "categories"]);
        let store = open_readonly(&self.data.join("browser.db"), grant).unwrap();
        let mut statement = store.connection().prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The names of the files in the database, relative to the media directory.
    pub fn names(&self) -> Vec<String> {
        let prefix = self.path("");
        let movies = self.movies().into_iter();
        movies
            .map(|movie| movie.path.strip_prefix(&prefix).unwrap().to_owned())
            .collect()
    }

    /// Waits for every task to end and returns the last one.
    pub async fn settled(&self) -> Task {
        self.settled_within(Duration::from_secs(60)).await
    }

    pub async fn settled_within(&self, limit: Duration) -> Task {
        let deadline = Instant::now() + limit;
        loop {
            let tasks = self.world.host().tasks();
            let ended = |task: &Task| {
                use TaskState::{Cancelled, Done, Failed};
                matches!(task.state, Done | Failed | Cancelled)
            };
            if !tasks.is_empty() && tasks.iter().all(ended) {
                return tasks.last().unwrap().clone();
            }
            assert!(Instant::now() < deadline, "still running: {tasks:#?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// CPU seconds and peak memory of the module and of storaged so far.
    pub fn usage(&self, module: u32) -> String {
        let storaged = self.storaged.lock().unwrap().as_ref().unwrap().id();
        let usage = |name: &str, pid: u32| {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            let fields: Vec<_> = stat.rsplit_once(')').unwrap().1.split(' ').collect();
            let ticks = |index: usize| fields[index].parse::<f64>().unwrap();
            let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
            let peak = status.lines().find(|line| line.starts_with("VmHWM"));
            let cpu = (ticks(12) + ticks(13)) / 100.0;
            format!("{name}: {cpu:.1} s CPU, {}", peak.unwrap_or_default())
        };
        format!("{}; {}", usage("scan", module), usage("storaged", storaged))
    }

    pub fn start_storaged(&self) {
        let log = fs::File::create(self.world.dir().join("storaged.log")).unwrap();
        let root: String = ROOT_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
        let child = Command::new(storaged())
            .env_clear()
            .env("MT_SOCKET", self.real_socket())
            .env("MT_DATA_DIR", &self.data)
            .env("MT_INTERNAL_ROOT", root)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        *self.storaged.lock().unwrap() = Some(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while UnixStream::connect(self.real_socket()).is_err() {
            assert!(Instant::now() < deadline, "storaged did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn kill_storaged(&self) {
        if let Some(mut child) = self.storaged.lock().unwrap().take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    fn real_socket(&self) -> PathBuf {
        self.world.dir().join("real-storaged.sock")
    }

    /// The in-memory host hands out tokens that a real storaged does not accept. So this
    /// takes the place of the in-memory storaged and signs each request again.
    fn relay(&self) {
        let real = self.real_socket();
        let relay = Router::new().fallback(move |request: Request| {
            let identity = request.headers()["x-mt-module"].to_str().unwrap();
            let client = client(&real, identity);
            async move { forward(&client, request).await }
        });
        let socket = self.world.dir().join("storaged.sock");
        fs::remove_file(&socket).unwrap();
        let listener = tokio::net::UnixListener::bind(socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, relay).await.unwrap() });
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.kill_storaged();
    }
}

/// Writes a file that is large enough to be recognised as a copy. It takes no space, and
/// `number` makes it one of its own.
pub fn write_large(path: &Path, number: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = fs::remove_file(path);
    let file = fs::File::create(path).unwrap();
    file.set_len(1024 * 1024 + number).unwrap();
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    file.set_modified(modified).unwrap();
}

async fn forward(client: &InternalClient, request: Request) -> Response {
    match client.send(request).await {
        Ok(response) => response,
        Err(error) => Response::builder()
            .status(503)
            .body(error.to_string().into())
            .unwrap(),
    }
}

fn client(socket: &Path, identity: &str) -> InternalClient {
    let mut mac = Hmac::<Sha256>::new_from_slice(&ROOT_KEY).unwrap();
    mac.update(identity.as_bytes());
    let token = InternalToken::from_bytes(&mac.finalize().into_bytes().into());
    InternalClient::new(socket, token).with_identity(identity)
}

/// Like the one of the testkit, but it also holds out on a machine that is very busy.
pub async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Builds `mt-storaged`; `CARGO_BIN_EXE_` only knows the programs of this package.
fn storaged() -> PathBuf {
    static BUILT: Once = Once::new();
    BUILT.call_once(|| {
        let mut build = Command::new(env!("CARGO"));
        build.args(["build", "--quiet", "-p", "storaged", "--bin", "mt-storaged"]);
        if !cfg!(debug_assertions) {
            build.arg("--release");
        }
        let built = build.current_dir(env!("CARGO_MANIFEST_DIR")).status();
        assert!(built.unwrap().success(), "cannot build mt-storaged");
    });
    Path::new(env!("CARGO_BIN_EXE_mod-scan")).with_file_name("mt-storaged")
}
