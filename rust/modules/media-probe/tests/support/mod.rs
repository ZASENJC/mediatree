//! media-probe、playback、subtitles 共用：夹具副本、金标与 HTTP 语料回放。

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{header, Request};
use mt_proc::Spec;
use sdk::context::ModulePaths;
use sdk::testkit::{Reply, TestWorld};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures")
}

/// 本测试程序专用的目录，内有 `fixtures/media` 的副本，并且是当前目录：
/// 夹具数据库里的路径是相对的 `fixtures/media/…`。同一程序内的测试共用它，
/// 要改媒体文件的测试各用各的影片。
pub fn workspace() -> &'static Path {
    static WORKSPACE: OnceLock<PathBuf> = OnceLock::new();
    WORKSPACE.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(env!("CARGO_CRATE_NAME"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("fixtures")).unwrap();
        let (from, to) = (fixtures().join("media"), dir.join("fixtures/media"));
        run("cp", &["-a", from.to_str().unwrap(), to.to_str().unwrap()]);
        std::env::set_current_dir(&dir).unwrap();
        dir
    })
}

/// 数据库与数据目录都是新的副本；媒体根目录与语料录制时一样是 `fixtures`。
pub async fn world(module: &str) -> TestWorld {
    let media_root = workspace().join("fixtures");
    let world = TestWorld::new(module).await;
    let database = world.dir().join("mediatree.db");
    fs::copy(fixtures().join("db/user-state.db"), &database).unwrap();
    let data = world.dir().join("data");
    fs::create_dir(&data).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    world.with_env("PATH", path).with_paths(ModulePaths {
        db_path: Some(database),
        data_dir: Some(data),
        media_root: Some(media_root),
        ..ModulePaths::default()
    })
}

/// 库已停用、媒体目录用到符号链接的三种情形：媒体目录本身是链接，数据库里写的是链接或
/// 实际位置；媒体目录里的各个库是链接。
pub async fn linked_worlds(module: &str) -> [TestWorld; 3] {
    let real = workspace().join("fixtures/media").canonicalize().unwrap();
    let link = |world: &TestWorld| {
        let link = world.dir().join("media");
        symlink(&real, &link).unwrap();
        link
    };
    let by_link = world(module).await;
    let media = link(&by_link);
    let by_link = move_library(by_link, &media, &media);
    let by_target = world(module).await;
    let media = link(&by_target);
    let by_target = move_library(by_target, &media, &real);
    let inner = world(module).await;
    let media = inner.dir().join("media");
    fs::create_dir(&media).unwrap();
    for library in fs::read_dir(&real).unwrap() {
        let library = library.unwrap();
        symlink(library.path(), media.join(library.file_name())).unwrap();
    }
    [by_link, by_target, move_library(inner, &media, &media)]
}

fn move_library(world: TestWorld, media_root: &Path, stored: &Path) -> TestWorld {
    let context = world.context(1);
    let (db, _) = mt_store::open_and_migrate(context.db_path.as_ref().unwrap()).unwrap();
    let stored = stored.to_str().unwrap();
    db.execute(
        "UPDATE movies SET path = ?1 || substr(path, length(media_root) + 1), media_root = ?1",
        [stored],
    )
    .unwrap();
    db.execute(
        "UPDATE library_settings SET media_root = ?1, enabled = 0",
        [stored],
    )
    .unwrap();
    world.with_paths(ModulePaths {
        db_path: context.db_path,
        data_dir: context.data_dir,
        media_root: Some(media_root.to_owned()),
        ..ModulePaths::default()
    })
}

pub fn run(program: &str, args: &[&str]) {
    let spec = Spec::new(program, args.iter().copied()).with_timeout(None);
    let output = mt_proc::run(spec).unwrap();
    assert!(output.success(), "{program}: {}", output.stderr.as_str());
}

/// 让独立进程把 `program` 换成一段脚本，其余程序不变。脚本里的 `$REAL_PATH` 能找到真的程序；
/// 每次运行把进程号记进 [`started`] 读取的文件。
pub fn with_fake(world: TestWorld, program: &str, script: &str) -> TestWorld {
    let tools = world.dir().join("tools");
    fs::create_dir(&tools).unwrap();
    let real = std::env::var("PATH").unwrap();
    let log = world.dir().join("started");
    let script = format!(
        "#!/bin/sh\nREAL_PATH='{real}'\necho $$ >> '{}'\n{script}\n",
        log.display()
    );
    fs::write(tools.join(program), script).unwrap();
    let executable = fs::Permissions::from_mode(0o755);
    fs::set_permissions(tools.join(program), executable).unwrap();
    let path = format!("{}:{real}", tools.display());
    world.with_env("PATH", path)
}

/// [`with_fake`] 的脚本运行过的进程号。
pub fn started(world: &TestWorld) -> Vec<u32> {
    let log = fs::read_to_string(world.dir().join("started")).unwrap_or_default();
    log.lines().map(|pid| pid.parse().unwrap()).collect()
}

pub fn golden(name: &str) -> Value {
    let path = fixtures().join("golden/playback_subtitles").join(name);
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// 清单声明的路由与金标 `route_contract.json` 相同。`check-all` 不核对 `stream`。
pub fn assert_contract(manifest: &str) {
    let manifest: Value = serde_json::from_str(manifest).unwrap();
    let contract = golden("route_contract.json");
    let rows = contract["rows"].as_array().unwrap().iter();
    let wanted: Vec<_> = rows.filter(|row| row["owner"] == manifest["id"]).collect();
    let declared = manifest["routes"].as_array().unwrap();
    assert_eq!(declared.len(), wanted.len());
    for row in wanted {
        let route = declared.iter().find(|route| route["id"] == row["id"]);
        let route = route.unwrap_or_else(|| panic!("{} is not declared", row["id"]));
        for key in ["method", "auth", "stream"] {
            assert_eq!(route[key], row[key], "{}: {key}", row["id"]);
        }
        // matchit 不允许 `{name}` 与 `{*name}` 并存，删除字体的路由因此写成通配。
        let path = route["path"].as_str().unwrap().replace("{*", "{");
        let recorded = row["path"].as_str().unwrap().replace("{*", "{");
        assert_eq!(path, recorded);
    }
}

/// 金标 `route_matrix.json` 里 `module.` 开头的行：处理函数给出的状态、响应头与响应体。
pub fn matrix(module: &str) -> Vec<Value> {
    let rows = golden("route_matrix.json")["rows"].take();
    let Value::Array(mut rows) = rows else {
        panic!("route_matrix.json has no rows");
    };
    rows.retain(|row| row["route_id"].as_str().unwrap().split('.').next() == Some(module));
    assert!(!rows.is_empty(), "no rows for {module}");
    rows
}

pub fn assert_row_headers(row: &Value, reply: &Reply) {
    let request = &row["request"];
    assert_eq!(reply.status.as_u16(), row["status"], "{request}");
    let recorded = row["headers"].as_object().unwrap();
    for (name, value) in recorded {
        let actual = reply.headers.get(name).map(|v| v.to_str().unwrap());
        assert_eq!(actual, value.as_str(), "{request}: {name}");
    }
    let origin = header::ACCESS_CONTROL_ALLOW_ORIGIN;
    let sent = reply.headers.contains_key(&origin);
    assert_eq!(sent, recorded.contains_key(origin.as_str()), "{request}");
}

pub fn assert_row(row: &Value, reply: &Reply) {
    assert_row_headers(row, reply);
    let request = &row["request"];
    if let Some(detail) = row.get("detail") {
        assert_eq!(reply.json()["detail"], *detail, "{request}");
    } else if let Some(body) = row.get("json") {
        assert_eq!(reply.json(), *body, "{request}");
    } else {
        assert_eq!(sha256(&reply.body), row["body_sha256"], "{request}");
    }
}

/// 语料里的一条请求与 Python 的响应。
pub struct Case(Value);

/// `module.` 开头的语料，按录制顺序。401 和空的通配段（`/api/media/`）由网关直接答复，
/// 不会到达模块，不在这里回放。
pub fn corpus(module: &str) -> Vec<Case> {
    let mut cases = Vec::new();
    for file in ["normal", "boundary", "error"] {
        let path = fixtures().join(format!("http-corpus/{file}.jsonl"));
        for line in fs::read_to_string(path).unwrap().lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let route = case["route_id"].as_str().unwrap();
            let path = case["request"]["path"].as_str().unwrap();
            let by_gateway = case["response"]["status"] == 401 || path.ends_with('/');
            if route.split('.').next() == Some(module) && !by_gateway {
                cases.push(Case(case));
            }
        }
    }
    cases.sort_by_key(|case| case.0["seq"].as_u64());
    assert!(!cases.is_empty(), "no corpus for {module}");
    cases
}

impl Case {
    pub fn id(&self) -> &str {
        self.0["case_id"].as_str().unwrap()
    }

    /// 登记过差异的用例由各测试单独判定。
    pub fn differs(&self) -> bool {
        self.0["diffs"]
            .as_array()
            .is_some_and(|diffs| !diffs.is_empty())
    }

    pub fn request(&self) -> Request<Body> {
        let recorded = &self.0["request"];
        let text = |key: &str| recorded[key].as_str().unwrap();
        let mut request = Request::builder()
            .method(text("method"))
            .uri(text("path"))
            .header("x-forwarded-proto", "http")
            .header("x-forwarded-host", "127.0.0.1")
            .header("x-forwarded-port", "28612");
        for (name, value) in recorded["headers"].as_object().unwrap() {
            request = request.header(name, value.as_str().unwrap());
        }
        request.body(Body::empty()).unwrap()
    }

    /// 状态、录下的每个响应头和响应体都与 Python 相同。
    pub fn assert_matches(&self, reply: &Reply) {
        let (id, recorded) = (self.id(), &self.0["response"]);
        assert_eq!(reply.status.as_u16(), recorded["status"], "{id}");
        for (name, value) in recorded["headers"].as_object().unwrap() {
            let actual = reply.headers.get(name).map(|v| v.to_str().unwrap());
            assert_eq!(actual, value.as_str(), "{id}: {name}");
        }
        let sent = reply.headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        let wanted = recorded["headers"].get("access-control-allow-origin");
        assert_eq!(sent.is_some(), wanted.is_some(), "{id}: CORS");
        let volatile = self.0["volatile"].as_array().unwrap();
        if volatile.contains(&"response.body.sha256".into()) {
            return;
        }
        let body = &recorded["body"];
        if let Some(text) = body["text"].as_str().filter(|_| body["inline"] == true) {
            assert_eq!(reply.text(), text, "{id}");
        }
        assert_eq!(sha256(&reply.body), body["sha256"], "{id}");
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
