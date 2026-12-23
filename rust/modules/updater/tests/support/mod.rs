//! 测试环境：内存里的 GitHub、接受重启请求的 host，以及假的 `docker`。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::post;
use axum::Json;
use bytes::Bytes;
use mt_net::{Hop, NetError, Response, SendFuture, Transport};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use sdk::context::ModulePaths;
use sdk::testkit::{Reply, TestApp, TestWorld};
use sdk::InternalClient;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use updater::{Environment, Locations, Updater};

pub const PLATFORM: &str = if cfg!(target_arch = "aarch64") {
    "linux-arm64"
} else {
    "linux-amd64"
};
const RELEASES: &str = "https://api.github.com/repos/ZASENJC/mediatree/releases";
const DOWNLOADS: &str = "https://github.com/ZASENJC/mediatree/releases/download";
const KEY: &str = "release-1";

pub fn repository() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    root.canonicalize().unwrap()
}

pub fn golden(name: &str) -> Value {
    let directory = repository().join("fixtures/golden/updater_delivery");
    serde_json::from_slice(&fs::read(directory.join(name)).unwrap()).unwrap()
}

pub fn cases(recorded: &Value) -> impl Iterator<Item = &Value> {
    recorded.as_array().unwrap().iter()
}

pub fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub fn detail(reply: &Reply) -> String {
    text(&reply.json()["detail"]).to_owned()
}

// ---- 上游 ----

type Answer = Result<Response, NetError>;
type Hook = Box<dyn FnMut(&Hop) -> Option<Answer> + Send>;

/// 内存里的 GitHub 与 DockerHub，支持分段下载。没有的地址等同于断网。
#[derive(Default)]
pub struct Site {
    files: Mutex<BTreeMap<String, Bytes>>,
    releases: Mutex<Vec<Value>>,
    hook: Mutex<Option<Hook>>,
    /// 写锁期间应用包的下载停住不动。
    pub downloads: tokio::sync::RwLock<()>,
    pub requests: Mutex<Vec<String>>,
}

impl std::fmt::Debug for Site {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Site")
    }
}

pub fn answer(status: u16, body: impl Into<Bytes>) -> Answer {
    Ok(Response {
        status,
        headers: Vec::new(),
        body: body.into(),
    })
}

impl Site {
    pub fn put(&self, url: &str, body: impl Into<Bytes>) {
        self.files
            .lock()
            .unwrap()
            .insert(url.to_owned(), body.into());
    }

    pub fn read(&self, url: &str) -> Bytes {
        self.files.lock().unwrap()[url].clone()
    }

    /// 每次请求先问它；返回 `None` 时照常回答。
    pub fn intercept(&self, hook: impl FnMut(&Hop) -> Option<Answer> + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    pub fn restore(&self) {
        *self.hook.lock().unwrap() = None;
    }

    /// 发布一个版本，返回清单的地址。
    pub fn publish(&self, package: &Package) -> String {
        let (version, archive) = (&package.version, package.archive());
        let name = |suffix: &str| format!("mediatree-app-{version}{suffix}");
        let archive_name = name(&format!("-{PLATFORM}.tar.gz"));
        let mut manifest = json!({
            "version": version, "base_api": 2, "requires_image_update": false, "reason": "",
            "archive": archive_name, "sha256": sha256(&archive), "size": archive.len(), "notes": "",
            "archives": { PLATFORM: {
                "archive": archive_name, "sha256": sha256(&archive), "size": archive.len(),
            }},
        });
        for (key, value) in package.manifest.as_object().into_iter().flatten() {
            let changed = manifest.pointer_mut(&format!("/{key}"));
            *changed.expect("the field exists") = value.clone();
        }
        let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
        let mut files = vec![
            (name(".manifest.json"), manifest.clone()),
            (archive_name, archive),
        ];
        if let Some(signer) = &package.signer {
            files.push((name(".manifest.json.sig"), signer.sign(&manifest)));
        }
        let assets = files.into_iter().map(|(name, content)| {
            let url = format!("{DOWNLOADS}/{version}/{name}");
            let size = content.len();
            self.put(&url, content);
            json!({ "name": name, "browser_download_url": url, "size": size })
        });
        let release = json!({
            "tag_name": version, "name": version, "body": format!("{version} 的说明"),
            "published_at": "2026-12-22T00:00:00Z", "html_url": "https://github.com/x",
            "assets": assets.collect::<Vec<_>>(),
        });
        self.put(&format!("{RELEASES}/tags/{version}"), release.to_string());
        let mut releases = self.releases.lock().unwrap();
        releases.insert(0, release);
        self.put(RELEASES, json!(*releases).to_string());
        format!("{DOWNLOADS}/{version}/mediatree-app-{version}.manifest.json")
    }

    /// 写成 `MT_NET_REPLAY_DIR` 的格式，给独立进程用。
    pub fn record(&self, directory: &Path) {
        fs::create_dir_all(directory).unwrap();
        let mut tape = String::new();
        for (index, (url, body)) in self.files.lock().unwrap().iter().enumerate() {
            let name = format!("{index}.body");
            fs::write(directory.join(&name), body).unwrap();
            let line = json!({
                "replay_key": mt_net::replay_key("GET", &url.parse().unwrap()),
                "status": 200, "body_path": name, "body_sha256": sha256(body),
            });
            tape += &format!("{line}\n");
        }
        fs::write(directory.join("tape.jsonl"), tape).unwrap();
    }

    fn respond(&self, hop: &Hop) -> Answer {
        let url = hop.url.to_string();
        self.requests.lock().unwrap().push(url.clone());
        if let Some(answer) = self
            .hook
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|hook| hook(hop))
        {
            return answer;
        }
        let files = self.files.lock().unwrap();
        let Some(body) = files.get(&url) else {
            return Err(NetError::NotRecorded(url));
        };
        let range = hop.headers.iter().find(|(name, _)| name == "range");
        let Some((_, range)) = range else {
            return answer(200, body.clone());
        };
        let (first, last) = range["bytes=".len()..].split_once('-').unwrap();
        let (first, last): (usize, usize) = (first.parse().unwrap(), last.parse().unwrap());
        let content_range = format!("bytes {first}-{last}/{}", body.len());
        Ok(Response {
            status: 206,
            headers: vec![("content-range".to_owned(), content_range)],
            body: body.slice(first..=last.min(body.len() - 1)),
        })
    }
}

impl Transport for Site {
    fn send(&self, hop: Hop) -> SendFuture<'_> {
        Box::pin(async move {
            if hop.url.path().ends_with(".tar.gz") {
                let _open = self.downloads.read().await;
                return self.respond(&hop);
            }
            self.respond(&hop)
        })
    }
}

pub fn sha256(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---- 应用包 ----

pub struct Signer {
    name: String,
    pair: Ed25519KeyPair,
}

impl Signer {
    pub fn new(name: &str, seed: u8) -> Self {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        Self {
            name: name.to_owned(),
            pair,
        }
    }

    /// 与 `cargo xtask sign` 的格式相同。
    fn sign(&self, manifest: &[u8]) -> Vec<u8> {
        use base64::Engine as _;
        let signature = self.pair.sign(manifest);
        let encoded = base64::engine::general_purpose::STANDARD.encode(signature);
        format!("{} {encoded}\n", self.name).into_bytes()
    }

    /// 与 `cargo xtask keygen` 的格式相同。
    pub fn trust(&self, keys: &Path) {
        fs::create_dir_all(keys).unwrap();
        let public = self.pair.public_key().as_ref().iter();
        let public: String = public.map(|byte| format!("{byte:02x}")).collect();
        fs::write(keys.join(format!("{}.pub", self.name)), public + "\n").unwrap();
    }
}

/// 归档成员：普通文件，或指向 `link` 的链接。
#[derive(Clone)]
pub struct Member {
    pub name: String,
    pub content: Vec<u8>,
    pub link: Option<(tar::EntryType, String)>,
}

impl Member {
    fn mode(&self) -> u32 {
        let directory = self.name.rsplit_once('/').unwrap_or_default().0;
        let is_program = directory == "bin" || directory.ends_with("/bin");
        if is_program {
            0o755
        } else {
            0o644
        }
    }
}

pub fn file(name: &str, content: impl Into<Vec<u8>>) -> Member {
    Member {
        name: name.to_owned(),
        content: content.into(),
        link: None,
    }
}

/// 压缩不动的内容，归档因此有 `bytes` 这么大。
pub fn noise(bytes: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let words = std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()
    });
    words.take(bytes / 8).flatten().collect()
}

pub struct Package {
    pub version: String,
    pub members: Vec<Member>,
    /// 覆盖清单里的字段，键是 JSON 指针（不含开头的 `/`）。
    pub manifest: Value,
    pub signer: Option<Signer>,
}

impl Package {
    pub fn new(version: &str) -> Self {
        let manifest = json!({ "version": version, "base_api": 2, "platform": PLATFORM });
        Self {
            version: version.to_owned(),
            members: vec![
                file("VERSION", format!("{version}\n")),
                file("bin/mt-host", format!("host {version}")),
                file("frontend/dist/index.html", format!("page {version}")),
                file("manifest.json", manifest.to_string()),
            ],
            manifest: Value::Null,
            signer: Some(Signer::new(KEY, 1)),
        }
    }

    pub fn without(mut self, name: &str) -> Self {
        self.members.retain(|member| member.name != name);
        self
    }

    pub fn with(mut self, member: Member) -> Self {
        self.members.retain(|existing| existing.name != member.name);
        self.members.push(member);
        self
    }

    pub fn manifest(mut self, manifest: Value) -> Self {
        self.manifest = manifest;
        self
    }

    pub fn signed(mut self, signer: Option<Signer>) -> Self {
        self.signer = signer;
        self
    }

    pub fn archive(&self) -> Vec<u8> {
        let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(gzip);
        for member in &self.members {
            let mut header = tar::Header::new_gnu();
            header.set_size(member.content.len() as u64);
            header.set_mode(member.mode());
            if let Some((kind, target)) = &member.link {
                header.set_entry_type(*kind);
                if !target.is_empty() {
                    header.set_link_name(target).unwrap();
                }
            }
            // `set_path` 会拒绝恶意路径，所以直接写进文件头。
            let name = member.name.as_bytes();
            header.as_old_mut().name[..name.len()].copy_from_slice(name);
            header.set_cksum();
            archive.append(&header, member.content.as_slice()).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }

    /// 直接放进 `directory`，等同于以前装好的版本。
    pub fn unpack(&self, directory: &Path) {
        for member in &self.members {
            let path = directory.join(&member.name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &member.content).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(member.mode())).unwrap();
        }
    }
}

// ---- 模块 ----

pub struct Rig {
    pub world: TestWorld,
    pub site: Arc<Site>,
    pub environment: Environment,
    restarts: Arc<Mutex<Vec<Value>>>,
}

impl Rig {
    /// 镜像内置版本是 `base`，没有装过应用包。
    pub async fn new(base: &str) -> Self {
        let world = TestWorld::new("updater").await;
        let data = world.dir().join("data");
        Self::with_data(world, data, base)
    }

    pub fn with_data(world: TestWorld, data: PathBuf, base: &str) -> Self {
        fs::create_dir_all(data.join("updates")).unwrap();
        fs::create_dir_all(data.join("releases")).unwrap();
        let world = world.with_paths(ModulePaths {
            data_dir: Some(data.clone()),
            ..ModulePaths::default()
        });
        let directory = world.dir().join("image/base");
        Package::new(base).unpack(&directory);
        let keys = directory.with_file_name("keys");
        Signer::new(KEY, 1).trust(&keys);
        let (restarts, host) = host(world.dir());
        let site = Arc::new(Site::default());
        let transport: Arc<dyn Transport> = site.clone();
        let environment = Environment {
            data,
            locations: Locations {
                app: directory.clone(),
                base: directory,
                version_file: None,
                source: None,
            },
            keys,
            transport,
            docker: "/nonexistent/docker".to_owned(),
            docker_socket: world.dir().join("docker.sock"),
            host: Some(host),
            pause: Duration::from_millis(5),
            before_restart: Duration::from_millis(20),
        };
        Self {
            world,
            site,
            environment,
            restarts,
        }
    }

    pub async fn app(&self) -> TestApp<Updater> {
        let environment = self.environment.clone();
        self.world
            .mount(|_| Updater::new(environment).unwrap())
            .await
    }

    /// 让独立进程使用同样的环境，GitHub 换成录制。
    pub fn for_processes(mut self) -> Self {
        let tape = self.world.dir().join("tape");
        self.site.record(&tape);
        let locations = &self.environment.locations;
        self.world = self
            .world
            .with_env("MT_NET_OFFLINE", "1")
            .with_env("MT_NET_REPLAY_DIR", tape)
            .with_env("MEDIATREE_BASE_DIR", &locations.base)
            .with_env("MEDIATREE_APP_DIR", &locations.app);
        self
    }

    pub fn releases(&self) -> PathBuf {
        self.environment.data.join("releases")
    }

    pub fn updates(&self) -> PathBuf {
        self.environment.data.join("updates")
    }

    pub fn pointer(&self, name: &str) -> String {
        let pointer = fs::read_to_string(self.releases().join(name));
        pointer.unwrap_or_default().trim().to_owned()
    }

    pub fn point(&self, name: &str, version: &str) {
        fs::write(self.releases().join(name), format!("{version}\n")).unwrap();
    }

    /// 装好 `version` 并让它成为正在运行的版本。
    pub fn run_package(&mut self, version: &str) {
        let directory = self.releases().join(version);
        Package::new(version).unpack(&directory);
        self.point("current", version);
        self.environment.locations.app = directory;
    }

    /// 像启动程序那样按 `current` 选择要运行的版本。
    pub fn boot(&mut self) {
        let locations = &self.environment.locations;
        let directory = self.releases().join(self.pointer("current"));
        let packaged = !self.pointer("current").is_empty() && directory.join("VERSION").exists();
        self.environment.locations.app = if packaged {
            directory
        } else {
            locations.base.clone()
        };
    }

    pub fn status(&self) -> Value {
        let status = fs::read(self.updates().join("status.json"));
        serde_json::from_slice(&status.unwrap_or_default()).unwrap_or_default()
    }

    pub fn restarts(&self) -> usize {
        self.restarts.lock().unwrap().len()
    }

    /// 没有半成品，`current` 指向的版本是完整的。
    pub fn assert_startable(&self) {
        let current = self.pointer("current");
        if !current.is_empty() {
            let directory = self.releases().join(&current);
            for member in Package::new(&current).members {
                let content = fs::read(directory.join(&member.name));
                assert_eq!(
                    content.unwrap(),
                    member.content,
                    "{current}/{}",
                    member.name
                );
            }
        }
        assert!(!listing(&self.releases())
            .iter()
            .any(|it| it.ends_with(".staging")));
    }
}

pub fn listing(directory: &Path) -> Vec<String> {
    let entries = fs::read_dir(directory).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// 只接受 `POST /internal/restart` 的 host。
fn host(directory: &Path) -> (Arc<Mutex<Vec<Value>>>, InternalClient) {
    let socket = directory.join("restart.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let restarts = Arc::<Mutex<Vec<Value>>>::default();
    let restart = |State(seen): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
        seen.lock().unwrap().push(body);
        Json(json!({ "ok": true }))
    };
    let router = axum::Router::new()
        .route("/internal/restart", post(restart))
        .with_state(Arc::clone(&restarts));
    tokio::spawn(async move { axum::serve(listener, router).await });
    let token = sdk::InternalToken::parse(&"ab".repeat(32)).unwrap();
    (restarts, InternalClient::new(socket, token))
}

pub async fn perform(app: &TestApp<Updater>, version: &str) -> Reply {
    app.post("/api/update/perform", json!({ "version": version }))
        .await
}

// ---- Docker ----

/// 假的 `docker`：记录每次调用，助手容器的脚本用 dash 真的执行。
pub struct FakeDocker {
    pub directory: PathBuf,
}

impl FakeDocker {
    pub fn install(rig: &mut Rig, inspected: &Value) -> Self {
        let directory = rig.world.dir().join("docker");
        fs::create_dir_all(directory.join("bin")).unwrap();
        fs::write(
            directory.join("inspect.json"),
            json!([inspected]).to_string(),
        )
        .unwrap();
        fs::write(&rig.environment.docker_socket, "").unwrap();
        let program = directory.join("bin/docker");
        let mut script = fs::File::create(&program).unwrap();
        script
            .write_all(include_bytes!("docker.sh"))
            .and_then(|()| script.set_permissions(fs::Permissions::from_mode(0o755)))
            .unwrap();
        rig.environment.docker = program.to_str().unwrap().to_owned();
        Self { directory }
    }

    /// 让某个子命令失败，或改变它的回答，见 `docker.sh`。
    pub fn set(&self, name: &str, value: &str) {
        fs::write(self.directory.join(name), value).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.directory.join(name)).unwrap_or_default()
    }

    pub fn calls(&self) -> Vec<String> {
        self.read("calls").lines().map(str::to_owned).collect()
    }
}
