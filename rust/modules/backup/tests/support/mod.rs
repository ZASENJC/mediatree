//! 测试环境：内存版 host，加上真实的 `mt-storaged` 进程。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, Request};
use hmac::{Hmac, Mac as _};
use sdk::context::ModulePaths;
use sdk::testkit::{Reply, TestApp, TestWorld};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};

use backup::Backup;

const ROOT_KEY: [u8; 32] = [7; 32];

pub fn repository() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

pub fn golden(name: &str) -> Value {
    let path = repository().join("fixtures/golden/backup").join(name);
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// 金标数据库的一处损坏。
#[derive(Debug, Clone, Copy)]
pub enum Damage {
    /// 索引里错一个字符，看上去一切正常。
    Index,
    /// 影片表少了一页，SQLite 仍能打开。
    Movies,
    /// 表的清单，SQLite 打不开。
    Schema,
    /// 文件头。
    Header,
}

/// 数据目录里是金标数据库，`admin.*` 由真实的 storaged 执行。
pub struct Rig {
    pub world: TestWorld,
    pub data: PathBuf,
    pub storaged: Arc<Storaged>,
}

impl Rig {
    pub async fn new() -> Self {
        let world = TestWorld::new("backup").await;
        let data = world.dir().join("data");
        fs::create_dir(&data).unwrap();
        Self::with_data(world, data)
    }

    pub fn with_data(world: TestWorld, data: PathBuf) -> Self {
        let database = data.join("browser.db");
        fs::copy(repository().join("fixtures/db/golden.db"), &database).unwrap();
        let storaged = Arc::new(Storaged::start(world.dir(), &data));
        for name in ["admin.snapshot", "admin.restore"] {
            let storaged = Arc::clone(&storaged);
            world.storaged().on(name, move |args| {
                // 替身在工作线程里调用这个函数，不能把它堵住。
                tokio::task::block_in_place(|| storaged.command("backup", name, args)).map_err(
                    |(status, answer)| {
                        let code = answer["code"].as_str().unwrap_or("unknown").to_owned();
                        (status, code)
                    },
                )
            });
        }
        let world = world.with_paths(ModulePaths {
            data_dir: Some(data.clone()),
            db_path: Some(database),
            ..ModulePaths::default()
        });
        Self {
            world,
            data,
            storaged,
        }
    }

    pub async fn app(&self) -> TestApp<Backup> {
        self.world
            .mount(|platform| Backup::new(platform).unwrap())
            .await
    }

    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }

    pub fn database(&self) -> PathBuf {
        self.data.join("browser.db")
    }

    /// 正式库的影片数。
    pub fn movies(&self) -> u64 {
        count(&self.database(), "movies")
    }

    /// 换成同一个库的损坏版本，返回它的内容。storaged 在这期间重启。
    pub fn damage(&self, damage: Damage) -> Vec<u8> {
        const PAGE: usize = 4096;
        self.storaged.kill();
        let mut content = fs::read(repository().join("fixtures/db/golden.db")).unwrap();
        match damage {
            Damage::Index => content[5 * PAGE - 60] ^= 1,
            Damage::Movies => content[37 * PAGE..38 * PAGE].fill(0),
            Damage::Schema => content[21 * PAGE..22 * PAGE].fill(0),
            Damage::Header => content[..PAGE].fill(0),
        }
        for suffix in ["-wal", "-shm"] {
            let _ = fs::remove_file(self.data.join(format!("browser.db{suffix}")));
        }
        fs::write(self.database(), &content).unwrap();
        self.storaged.restart();
        content
    }

    /// 恢复损坏的库时留底的文件夹，旧的在前。
    pub fn damaged_copies(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(&self.data).unwrap();
        let mut found: Vec<_> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains(".damaged-"))
            .collect();
        found.sort();
        found
    }

    /// 写一条数据，它会留在 `-wal` 里。
    pub fn add_category(&self, name: &str) {
        self.storaged
            .command(
                "catalog",
                "catalog.categories.create",
                &json!({ "name": name }),
            )
            .unwrap();
    }

    /// 像扫描那样清理一部文件已不存在的影片，返回它的媒体库和路径。
    pub fn clean_up(&self, id: i64) -> (String, String) {
        let grant = mt_store::ReadGrant::all_tables(["movies"]);
        let store = mt_store::open_readonly(&self.database(), grant).unwrap();
        let sql = "SELECT media_root, path FROM movies WHERE id = ?1";
        let row = store
            .connection()
            .query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?)));
        let (root, path): (String, String) = row.unwrap();
        let args = json!({
            "media_root": root, "movies": [{ "id": id, "path": path }], "guard_report": {},
        });
        let done = self.storaged.leased(&root, "scan.remove_movies", args);
        assert_eq!(done, json!({ "removed": 1 }));
        (root, path)
    }

    /// 文件回来后像扫描那样恢复它的记录，返回恢复了几部。
    pub fn bring_back(&self, root: &str, path: &str) -> usize {
        let saved = mt_store::removed::list(&self.data, root, &Default::default());
        let saved = saved.iter().filter(|movie| movie.path == path);
        let movies: Vec<_> = saved
            .map(|movie| json!({ "entry": movie.entry, "path": path, "forget_scraped": false }))
            .collect();
        let args = json!({ "media_root": root, "movies": movies });
        let done = self.storaged.leased(root, "scan.restore_movies", args);
        done["restored"].as_array().unwrap().len()
    }

    /// `removed/` 或 `removed.pre-restore/` 里的文件与内容。
    pub fn removed(&self, folder: &str) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        for library in fs::read_dir(self.data.join(folder)).into_iter().flatten() {
            for file in fs::read_dir(library.unwrap().path()).unwrap() {
                let file = file.unwrap();
                let name = file.file_name().into_string().unwrap();
                found.insert(name, fs::read_to_string(file.path()).unwrap());
            }
        }
        found
    }

    /// 放一份清理存档，里面是一部数据库里没有的影片。
    pub fn save_removed(&self, name: &str, id: i64) {
        let folder = mt_store::removed::library_folder("/gone");
        let movie = json!({ "id": id, "path": format!("/gone/{id}.mkv"), "media_root": "/gone" });
        let content = mt_store::removed::sealed(&json!({ "movie": movie }).to_string());
        let file = self.data.join(folder).join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    /// 暂存区与快照都没有残留。
    pub fn assert_no_leftovers(&self) {
        for directory in [self.data.join(".restore"), self.backups()] {
            for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
                let name = entry.file_name().into_string().unwrap();
                assert!(
                    name.starts_with("mediatree_")
                        || !entry.path().starts_with(self.data.join(".restore"))
                            && !name.starts_with('.'),
                    "left behind: {name}"
                );
            }
        }
    }
}

pub fn count(database: &Path, table: &str) -> u64 {
    let grant = mt_store::ReadGrant::all_tables([table, "sqlite_master"]);
    let store = mt_store::open_readonly(database, grant).unwrap();
    let sql = format!("SELECT COUNT(*) FROM {table}");
    let count: i64 = store
        .connection()
        .query_row(&sql, [], |row| row.get(0))
        .unwrap();
    count as u64
}

pub fn sha256(path: &Path) -> String {
    let digest = Sha256::digest(fs::read(path).unwrap());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `GET /api/backup`，鉴权级别与网关转发时相同。
pub async fn download(app: &TestApp<Backup>, uri: &str) -> Reply {
    let request = Request::get(uri).header("x-mt-auth", "download");
    app.send(request.body(Body::empty()).unwrap()).await
}

/// 只含 `file` 一个字段的上传请求。
pub fn upload(name: &str, content: &[u8]) -> Request<Body> {
    let mut body = format!(
        "--mt\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(b"\r\n--mt--\r\n");
    Request::post("/api/restore/upload")
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=mt")
        .header(header::CONTENT_LENGTH, body.len())
        .body(Body::from(body))
        .unwrap()
}

pub fn detail(reply: &Reply) -> String {
    reply.json()["detail"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub struct Member {
    pub name: String,
    pub kind: tar::EntryType,
    pub content: Vec<u8>,
}

pub fn file(name: &str, content: impl Into<Vec<u8>>) -> Member {
    Member {
        name: name.to_owned(),
        kind: tar::EntryType::Regular,
        content: content.into(),
    }
}

pub fn archive(members: &[Member]) -> Vec<u8> {
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(gzip);
    for member in members {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(member.kind);
        header.set_size(member.content.len() as u64);
        header.set_mode(0o644);
        // `set_path` 会拒绝恶意路径，所以直接写进文件头。
        let name = member.name.as_bytes();
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        if member.kind.is_symlink() || member.kind.is_hard_link() {
            header.set_link_name("/etc").unwrap();
        }
        header.set_cksum();
        archive.append(&header, member.content.as_slice()).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}

/// 归档里的成员：名字、是否目录、大小。
pub fn members(archive: &[u8]) -> Vec<(String, bool, u64)> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    let entries = archive.entries().unwrap().map(|entry| {
        let entry = entry.unwrap();
        let name = entry.path().unwrap().to_string_lossy().into_owned();
        let directory = entry.header().entry_type().is_dir();
        (
            name.trim_end_matches('/').to_owned(),
            directory,
            entry.size(),
        )
    });
    entries.collect()
}

/// 独立的 `mt-storaged` 进程。
pub struct Storaged {
    child: std::sync::Mutex<Child>,
    directory: PathBuf,
    data: PathBuf,
}

impl Storaged {
    fn start(directory: &Path, data: &Path) -> Self {
        let storaged = Self {
            child: std::sync::Mutex::new(launch(directory, data)),
            directory: directory.to_owned(),
            data: data.to_owned(),
        };
        storaged.wait();
        storaged
    }

    /// `kill -9` 之后像 host 那样重新启动。
    pub fn restart(&self) {
        self.kill();
        *self.child.lock().unwrap() = launch(&self.directory, &self.data);
        self.wait();
    }

    fn wait(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while UnixStream::connect(self.socket()).is_err() {
            let log = || fs::read_to_string(self.directory.join("storaged.log")).unwrap();
            assert!(
                Instant::now() < deadline,
                "storaged did not start: {}",
                log()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn socket(&self) -> PathBuf {
        self.directory.join("real-storaged.sock")
    }

    /// 以 `module` 的身份执行一条命令。失败时返回状态码与响应体。
    pub fn command(&self, module: &str, name: &str, args: &Value) -> Result<Value, (u16, Value)> {
        self.send(module, name, &json!({ "args": args }))
    }

    /// 以扫描模块的身份占住媒体库，执行一条需要租约的命令。
    pub fn leased(&self, root: &str, name: &str, args: Value) -> Value {
        let scope = format!("library:{root}");
        let lease = json!({ "scope": scope, "ttl_ms": 60_000 });
        let granted = self.command("scan", "lease.acquire", &lease).unwrap();
        let body = json!({ "scope": scope, "fence": granted["fence"], "args": args });
        self.send("scan", name, &body).unwrap()
    }

    fn send(&self, module: &str, name: &str, body: &Value) -> Result<Value, (u16, Value)> {
        let identity = format!("{module}@1");
        let mut mac = Hmac::<Sha256>::new_from_slice(&ROOT_KEY).unwrap();
        mac.update(identity.as_bytes());
        let token = hex(&mac.finalize().into_bytes());
        let body = body.to_string();
        let mut socket = UnixStream::connect(self.socket()).map_err(|_| (503, Value::Null))?;
        let request = format!(
            "POST /cmd/{name} HTTP/1.1\r\nHost: storaged\r\nConnection: close\r\n\
             Content-Type: application/json\r\nX-MT-Module: {identity}\r\n\
             X-MT-Internal-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket
            .write_all(request.as_bytes())
            .map_err(|_| (503, Value::Null))?;
        let mut answer = String::new();
        socket
            .read_to_string(&mut answer)
            .map_err(|_| (503, Value::Null))?;
        let status = answer.split(' ').nth(1).unwrap_or("503").parse().unwrap();
        let body = answer.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        let answer: Value = serde_json::from_str(body).unwrap_or_default();
        if status == 200 {
            Ok(answer["result"].clone())
        } else {
            Err((status, answer))
        }
    }

    pub fn kill(&self) {
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Storaged {
    fn drop(&mut self) {
        self.kill();
    }
}

fn launch(directory: &Path, data: &Path) -> Child {
    let log = fs::File::create(directory.join("storaged.log")).unwrap();
    Command::new(program())
        .env_clear()
        .env("MT_SOCKET", directory.join("real-storaged.sock"))
        .env("MT_DATA_DIR", data)
        .env("MT_INTERNAL_ROOT", hex(&ROOT_KEY))
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap()
}

/// 编译并返回 `mt-storaged`。模块不能依赖服务 crate，所以不能用 `CARGO_BIN_EXE_`。
fn program() -> PathBuf {
    static BUILT: std::sync::Once = std::sync::Once::new();
    BUILT.call_once(|| {
        let built = Command::new(env!("CARGO"))
            .args(["build", "--quiet", "-p", "storaged", "--bin", "mt-storaged"])
            .current_dir(repository().join("rust"))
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
