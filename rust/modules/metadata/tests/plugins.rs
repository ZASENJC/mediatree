//! 设置页的刮削器管理。host 的插件接口由替身提供，真实进程的全流程见 `services/host` 的端到端测试。

mod support;

use std::fs;
use std::io::{Cursor, Write as _};
use std::path::Path;

use axum::body::Body;
use axum::http::Request;
use contracts::events::EventType;
use sdk::testkit::{eventually, TestApp};
use serde_json::{json, Value};
use support::{repository, PluginHost, Rig, Seed};
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

type App = TestApp<metadata::Metadata>;

const ROOT: &str = "/media/library";
const WASM: &[u8] = b"\0asm\x0d\0\x01\0";

fn manifest() -> Value {
    json!({
        "schema": 1, "id": "mysite", "kind": "wasm-plugin", "version": "1.0.0",
        "label": "我的网站", "description": "第一行\n第二行\u{202e}", "entry": "mysite.wasm",
        "wit": "mediatree:scraper@1", "supported_media_types": ["TV", "movie", "tv"],
        "permissions": { "net": ["b.example", "a.example"] },
    })
}

/// 改掉 `key` 的清单；`Null` 表示去掉它。
fn manifest_with(key: &str, value: Value) -> Value {
    let mut manifest = manifest();
    match value {
        Value::Null => drop(manifest.as_object_mut().unwrap().remove(key)),
        value => manifest[key] = value,
    }
    manifest
}

fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        let options = SimpleFileOptions::default();
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn package(manifest: &Value) -> Vec<u8> {
    let text = manifest.to_string();
    zip(&[("plugin.json", text.as_bytes()), ("mysite.wasm", WASM)])
}

async fn upload(app: &App, file_name: &str, content: &[u8]) -> (u16, Value) {
    let mut body = format!(
        "--edge\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\r\n"
    )
    .into_bytes();
    body.extend(content);
    body.extend(b"\r\n--edge--\r\n");
    let request = Request::post("/api/scraper-plugins/install")
        .header("content-type", "multipart/form-data; boundary=edge")
        .body(Body::from(body))
        .unwrap();
    let reply = app.send(request).await;
    (reply.status.as_u16(), reply.json())
}

async fn install(app: &App, manifest: &Value) -> Value {
    let (status, answer) = upload(app, "a.zip", &package(manifest)).await;
    assert_eq!(status, 200, "{answer}");
    answer["plugin"].clone()
}

/// `verb` 是 `enable`、`disable`，或空串表示删除。
async fn change(app: &App, name: &str, verb: &str) -> (u16, Value) {
    let request = match verb {
        "" => Request::delete(format!("/api/scraper-plugins/{name}")),
        verb => Request::post(format!("/api/scraper-plugins/{name}/{verb}")),
    };
    let reply = app.send(request.body(Body::empty()).unwrap()).await;
    (reply.status.as_u16(), reply.json())
}

async fn items(app: &App, path: &str) -> Vec<Value> {
    let answer = app.get(path).await.json();
    answer["items"].as_array().unwrap().clone()
}

/// 设置页列表里的一行。
async fn listed(app: &App, name: &str) -> Option<Value> {
    let rows = items(app, "/api/scraper-plugins").await;
    rows.into_iter().find(|row| row["name"] == name)
}

async fn choices(app: &App) -> Vec<Value> {
    let scrapers = items(app, "/api/scrapers").await;
    scrapers
        .into_iter()
        .map(|item| item["name"].clone())
        .collect()
}

fn names(directory: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

async fn start(seed: Seed) -> (Rig, PluginHost, App) {
    let rig = Rig::new(seed).await;
    let host = PluginHost::start(&rig);
    let app = rig.app().await;
    (rig, host, app)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_install_lists_what_python_lists() {
    let (_rig, _host, app) = start(Seed::default()).await;
    let corpus = repository().join("fixtures/http-corpus/normal.jsonl");
    let corpus = fs::read_to_string(corpus).unwrap();
    for (case, path) in [
        ("metadata.scrapers.normal", "/api/scrapers"),
        (
            "metadata.scraper_plugins.list.normal",
            "/api/scraper-plugins",
        ),
    ] {
        let mut cases = corpus
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let recorded = cases.find(|record| record["case_id"] == case).unwrap();
        let text = recorded["response"]["body"]["text"].as_str().unwrap();
        let recorded: Value = serde_json::from_str(text).unwrap();
        let without_times = |mut rows: Vec<Value>| {
            for row in &mut rows {
                let row = row.as_object_mut().unwrap();
                for column in ["installed_at", "updated_at"] {
                    let time = row.remove(column);
                    assert!(time.is_none_or(|time| time.is_string()));
                }
            }
            rows
        };
        let expected = without_times(recorded["items"].as_array().unwrap().clone());
        assert_eq!(without_times(items(&app, path).await), expected);
    }
}

// DIFF-014：旧的 Python 插件列得出来，但不能用，并说明该怎么办。
#[tokio::test(flavor = "multi_thread")]
async fn a_python_plugin_asks_for_a_new_version() {
    let seed = Seed::default()
        .plugin("oldsite", "plugin.py")
        .library(ROOT, "auto");
    let (rig, host, app) = start(seed).await;
    let files = rig.data().join("scraper_plugins/oldsite/1.0.0");
    fs::create_dir_all(&files).unwrap();
    let advice = "需要迁移到 Wasm 插件：旧的 Python 插件不能直接使用，原来的文件没有删除，\
                  请向插件作者索取新版本";
    let row = listed(&app, "oldsite").await.unwrap();
    assert_eq!(
        (&row["error"], &row["enabled"]),
        (&json!(advice), &json!(false))
    );
    assert!(!choices(&app).await.contains(&json!("oldsite")));
    let refused = (400, json!({ "detail": advice }));
    assert_eq!(change(&app, "oldsite", "enable").await, refused);

    let old = fs::read(repository().join("fixtures/http-corpus/assets/corpus_probe.zip")).unwrap();
    let expected = "这是旧的 Python 插件，不能安装，请向插件作者索取 Wasm 新版本";
    assert_eq!(
        upload(&app, "corpus_probe.zip", &old).await,
        (400, json!({ "detail": expected }))
    );

    // 作者的新版本用同一个名字，装上就换掉旧的。
    let plugin = install(&app, &manifest_with("id", json!("oldsite"))).await;
    assert_eq!(
        (&plugin["error"], &plugin["enabled"]),
        (&json!(""), &json!(false))
    );
    assert_eq!(change(&app, "oldsite", "enable").await.0, 200);
    assert_eq!(change(&app, "oldsite", "").await.0, 200);
    assert!(files.is_dir());
    assert_eq!(host.remembered("oldsite"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uploaded_plugin_from_install_to_delete() {
    let (rig, host, app) = start(Seed::default()).await;
    let plugins = rig.data().join("plugins");
    let mut plugin = install(&app, &manifest()).await;
    let row = plugin.as_object_mut().unwrap();
    assert!(row.remove("installed_at").unwrap().is_string());
    assert!(row.remove("updated_at").unwrap().is_string());
    assert_eq!(
        plugin,
        json!({ "name": "mysite", "version": "1.0.0", "label": "我的网站",
            "description": "第一行 第二行", "supported_media_types": ["movie", "tv"],
            "enabled": false, "builtin": false, "error": "",
            "net_hosts": ["a.example", "b.example"] })
    );
    assert_eq!(
        names(&plugins.join("mysite/1.0.0")),
        ["mysite.wasm", "plugin.json"]
    );
    assert_eq!(names(&plugins.join(".staging")), Vec::<String>::new());
    let stored = rig.rows("scraper_plugins");
    let stored = stored.iter().find(|row| row["name"] == "mysite").unwrap();
    let home = plugins.join("mysite/1.0.0");
    assert_eq!(stored["installed_path"], home.to_str().unwrap());
    assert_eq!(stored["entrypoint"], "mysite.wasm");
    assert!(!choices(&app).await.contains(&json!("mysite")));

    let (status, answer) = change(&app, "mysite", "enable").await;
    assert_eq!((status, &answer["plugin"]["enabled"]), (200, &json!(true)));
    assert_eq!(host.remembered("mysite"), Some(("1.0.0".to_owned(), true)));
    let chosen = items(&app, "/api/scrapers").await.pop().unwrap();
    assert_eq!(
        chosen,
        json!({ "name": "mysite", "label": "我的网站", "description": "第一行 第二行",
            "supported_media_types": ["movie", "tv"], "requires_api_key": false,
            "enabled": true, "builtin": false })
    );

    let (status, answer) = change(&app, "mysite", "disable").await;
    assert_eq!((status, &answer["plugin"]["enabled"]), (200, &json!(false)));
    assert_eq!(host.remembered("mysite"), Some(("1.0.0".to_owned(), false)));
    assert!(!choices(&app).await.contains(&json!("mysite")));

    assert_eq!(
        change(&app, "mysite", "").await,
        (200, json!({ "ok": true }))
    );
    assert_eq!(listed(&app, "mysite").await, None);
    assert!(!plugins.join("mysite").exists());
    assert_eq!(host.remembered("mysite"), None);
}

/// 更新已启用的插件之后，新内容要等用户再点启用。
#[tokio::test(flavor = "multi_thread")]
async fn an_update_waits_to_be_enabled() {
    let (rig, host, app) = start(Seed::default()).await;
    let versions = rig.data().join("plugins/mysite");
    for version in ["1.0.0", "1.1.0", "1.1.0"] {
        let plugin = install(&app, &manifest_with("version", json!(version))).await;
        assert_eq!(
            (&plugin["version"], &plugin["enabled"]),
            (&json!(version), &json!(false))
        );
        assert_eq!(names(&versions), [version]);
        assert_eq!(host.remembered("mysite"), Some((version.to_owned(), false)));
        assert_eq!(change(&app, "mysite", "enable").await.0, 200);
        assert_eq!(
            host.calls().last().unwrap(),
            &format!("enable mysite {version}")
        );
    }
}

/// 试运行没通过时，什么都不留下，旧版本照常使用。
#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_does_not_run_is_not_installed() {
    let (rig, host, app) = start(Seed::default()).await;
    let plugins = rig.data().join("plugins");
    let reason = "插件 mysite 无效：不是组件\n第二行";
    let refused = (
        400,
        json!({ "detail": "插件 mysite 无效：不是组件 第二行" }),
    );
    host.refuse("install", Some((422, "plugin_invalid", reason)));
    assert_eq!(upload(&app, "a.zip", &package(&manifest())).await, refused);
    assert_eq!(listed(&app, "mysite").await, None);
    assert_eq!(names(&plugins), [".staging"]);

    host.refuse("install", None);
    install(&app, &manifest()).await;
    assert_eq!(change(&app, "mysite", "enable").await.0, 200);
    let before = listed(&app, "mysite").await;
    host.refuse("install", Some((422, "plugin_invalid", reason)));
    let update = package(&manifest_with("version", json!("2.0.0")));
    assert_eq!(upload(&app, "a.zip", &update).await, refused);
    assert_eq!(listed(&app, "mysite").await, before);
    assert_eq!(names(&plugins.join("mysite")), ["1.0.0"]);
    assert_eq!(names(&plugins.join(".staging")), Vec::<String>::new());
    assert_eq!(host.remembered("mysite"), Some(("1.0.0".to_owned(), true)));
}

/// 数据库写不进去时撤下刚装的版本，旧版本继续运行。
#[tokio::test(flavor = "multi_thread")]
async fn an_installation_that_cannot_be_recorded_is_undone() {
    let (rig, host, app) = start(Seed::default()).await;
    let versions = rig.data().join("plugins/mysite");
    listed(&app, "auto").await.unwrap();
    rig.storaged.refuse("metadata.plugins.upsert", true);
    assert_eq!(upload(&app, "a.zip", &package(&manifest())).await.0, 500);
    assert!(!versions.exists());

    rig.storaged.refuse("metadata.plugins.upsert", false);
    install(&app, &manifest()).await;
    assert_eq!(change(&app, "mysite", "enable").await.0, 200);
    rig.storaged.refuse("metadata.plugins.upsert", true);
    let update = package(&manifest_with("version", json!("2.0.0")));
    assert_eq!(upload(&app, "a.zip", &update).await.0, 500);
    assert_eq!(names(&versions), ["1.0.0"]);
    assert_eq!(listed(&app, "mysite").await.unwrap()["version"], "1.0.0");
    eventually("the old version runs again", || {
        host.remembered("mysite") == Some(("1.0.0".to_owned(), true))
    })
    .await;
}

/// host 不答复时说明原因，不跳过试运行；它可能已经装好了，也要撤下来。
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_installed_while_the_host_does_not_answer() {
    let (rig, host, app) = start(Seed::default()).await;
    let plugins = rig.data().join("plugins");
    let silent = (503, json!({ "detail": "插件服务没有响应，请稍后再试" }));
    for carried_out in [false, true] {
        host.lose_answers(carried_out);
        host.refuse("install", (!carried_out).then_some((502, "", "")));
        assert_eq!(upload(&app, "a.zip", &package(&manifest())).await, silent);
        assert_eq!(names(&plugins), [".staging"]);
        assert_eq!(names(&plugins.join(".staging")), Vec::<String>::new());
        assert_eq!(listed(&app, "mysite").await, None);
    }

    host.lose_answers(false);
    install(&app, &manifest()).await;
    assert_eq!(change(&app, "mysite", "enable").await.0, 200);
    host.lose_answers(true);
    let update = package(&manifest_with("version", json!("2.0.0")));
    assert_eq!(upload(&app, "a.zip", &update).await, silent);
    assert_eq!(names(&plugins.join("mysite")), ["1.0.0"]);
    host.lose_answers(false);
    eventually("the old version runs again", || {
        host.remembered("mysite") == Some(("1.0.0".to_owned(), true))
    })
    .await;

    // 不是插件的错，不记到插件上。
    host.refuse("enable", Some((502, "", "")));
    assert_eq!(change(&app, "mysite", "enable").await, silent);
    assert_eq!(listed(&app, "mysite").await.unwrap()["error"], "");
}

// DIFF-120：上限放宽，超过时返回 413；清单要写明接口版本。
#[tokio::test(flavor = "multi_thread")]
async fn unusable_packages_are_refused_with_a_reason() {
    let (rig, host, app) = start(Seed::default()).await;
    let with = |key: &str, value: Value| package(&manifest_with(key, value));
    let good = package(&manifest());
    let text = manifest().to_string();
    let text = text.as_bytes();
    let many: Vec<_> = (0..33).map(|index| format!("{index}")).collect();
    let many: Vec<_> = many.iter().map(|name| (name.as_str(), &b""[..])).collect();
    let zeros = vec![0; 33 * 1024 * 1024];
    let mut large = good.clone();
    large.resize(16 * 1024 * 1024 + 1, 0);
    let mut huge = good.clone();
    huge.resize(17 * 1024 * 1024, 0);
    let entry = "Invalid plugin entrypoint";
    let kind = "plugin.json 的 schema 必须是 1，kind 必须是 wasm-plugin";
    let cases = [
        (
            "a.txt",
            good.clone(),
            400,
            "Only .zip scraper plugins are supported",
        ),
        ("a.zip", Vec::new(), 400, "Plugin archive is empty"),
        ("a.zip", b"not a zip".to_vec(), 400, "Invalid zip archive"),
        ("a.zip", large, 413, "插件包不能超过 16 MB"),
        ("a.zip", huge, 413, "插件包不能超过 16 MB"),
        (
            "a.zip",
            zip(&[("a", &zeros), ("b", &zeros)]),
            413,
            "插件包解压后不能超过 64 MB",
        ),
        (
            "a.zip",
            zip(&many),
            400,
            "Plugin archive has too many files",
        ),
        (
            "a.zip",
            zip(&[("a", b""), ("A", b"")]),
            400,
            "Duplicate plugin archive path",
        ),
        ("a.zip", zip(&[("a", b"")]), 400, "plugin.json required"),
        (
            "a.zip",
            zip(&[("plugin.json", b"{")]),
            400,
            "Invalid plugin.json",
        ),
        (
            "a.zip",
            zip(&[("plugin.json", b"[]")]),
            400,
            "plugin.json must be an object",
        ),
        (
            "a.zip",
            zip(&[("plugin.json", text)]),
            400,
            "Plugin entrypoint not found",
        ),
        (
            "a.zip",
            with("id", json!("../up")),
            400,
            "Invalid plugin name",
        ),
        ("a.zip", with("id", json!("My")), 400, "Invalid plugin name"),
        (
            "a.zip",
            with("id", json!("tmdb")),
            400,
            "Plugin name is reserved",
        ),
        (
            "a.zip",
            with("id", json!("bangumi")),
            400,
            "Plugin name is reserved",
        ),
        (
            "a.zip",
            with("id", json!("tmdb_tv_search")),
            400,
            "Plugin name is reserved",
        ),
        (
            "a.zip",
            with("id", json!("cache")),
            400,
            "Plugin name is reserved",
        ),
        (
            "a.zip",
            with("version", json!("../1")),
            400,
            "Invalid plugin version",
        ),
        (
            "a.zip",
            with("version", Value::Null),
            400,
            "Invalid plugin version",
        ),
        (
            "a.zip",
            with("label", json!(" \u{202e} ")),
            400,
            "Plugin label required",
        ),
        ("a.zip", with("entry", json!("mysite.py")), 400, entry),
        (
            "a.zip",
            with("entry", json!("../a.wasm")),
            400,
            "Plugin entrypoint not found",
        ),
        ("a.zip", with("kind", json!("native-module")), 400, kind),
        ("a.zip", with("schema", json!(2)), 400, kind),
        (
            "a.zip",
            with("supported_media_types", json!(["?"])),
            400,
            "supported_media_types required",
        ),
        (
            "a.zip",
            with("wit", Value::Null),
            400,
            "plugin.json 缺少 wit，应当是 mediatree:scraper@1",
        ),
        (
            "a.zip",
            with("wit", json!("mediatree:scraper@2")),
            400,
            "这个插件使用接口 mediatree:scraper@2，需要更新版本的 MediaTree",
        ),
    ];
    for (name, content, status, detail) in cases {
        let answer = upload(&app, name, &content).await;
        assert_eq!(answer, (status, json!({ "detail": detail })));
        assert_eq!(
            names(&rig.data().join("plugins/.staging")),
            Vec::<String>::new()
        );
    }
    assert_eq!(host.calls(), Vec::<String>::new());

    let empty = Request::post("/api/scraper-plugins/install").body(Body::empty());
    let reply = app.send(empty.unwrap()).await;
    assert_eq!(reply.status, 422);
    assert_eq!(reply.json()["detail"][0]["loc"], json!(["body", "file"]));

    // 比旧上限大得多的包可以装。
    let mut state = 1_u32;
    let noise = std::iter::repeat_with(|| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state.to_be_bytes()[0]
    });
    let noise: Vec<u8> = noise.take(5_000_000).collect();
    let content = zip(&[("plugin.json", text), ("mysite.wasm", &noise)]);
    assert!(content.len() > 2 * 1024 * 1024);
    assert_eq!(upload(&app, "A.ZIP", &content).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_cannot_start_stays_disabled() {
    let (rig, host, app) = start(Seed::default()).await;
    install(&app, &manifest()).await;
    let detail = format!("没有就绪\u{7}{}", "长".repeat(600));
    host.refuse("enable", Some((500, "plugin_failed", &detail)));
    let reason = format!("没有就绪 {}…", "长".repeat(195));
    let expected = json!({ "detail": format!("Plugin load failed: {reason}") });
    assert_eq!(change(&app, "mysite", "enable").await, (400, expected));
    let row = listed(&app, "mysite").await.unwrap();
    assert_eq!(
        (&row["enabled"], &row["error"]),
        (&json!(false), &json!(reason))
    );

    host.refuse("enable", None);
    host.report(Some(("crashloop", "进程退出：exit status: 1")));
    let expected = json!({ "detail": "Plugin load failed: 进程退出：exit status: 1" });
    assert_eq!(change(&app, "mysite", "enable").await, (400, expected));
    assert_eq!(listed(&app, "mysite").await.unwrap()["enabled"], false);
    assert_eq!(host.remembered("mysite"), Some(("1.0.0".to_owned(), false)));

    host.report(None);
    let (status, answer) = change(&app, "mysite", "enable").await;
    assert_eq!((status, &answer["plugin"]["error"]), (200, &json!("")));

    // 数据库没有记下“启用”，插件就不能留在运行状态。
    change(&app, "mysite", "disable").await;
    rig.storaged.refuse("metadata.plugins.set_enabled", true);
    assert_eq!(change(&app, "mysite", "enable").await.0, 500);
    assert_eq!(host.remembered("mysite"), Some(("1.0.0".to_owned(), false)));
}

#[tokio::test(flavor = "multi_thread")]
async fn builtins_can_be_switched_off_and_hidden() {
    let (rig, host, app) = start(Seed::default().library(ROOT, "bangumi")).await;
    let (status, answer) = change(&app, "bangumi", "disable").await;
    assert_eq!((status, &answer["plugin"]["enabled"]), (200, &json!(false)));
    assert!(!choices(&app).await.contains(&json!("bangumi")));
    assert!(listed(&app, "bangumi").await.is_some());
    assert_eq!(rig.rows("library_settings")[0]["scraper"], "bangumi");
    assert_eq!(change(&app, "bangumi", "enable").await.0, 200);
    assert!(choices(&app).await.contains(&json!("bangumi")));

    assert_eq!(
        change(&app, "bangumi", "").await,
        (200, json!({ "ok": true }))
    );
    assert_eq!(listed(&app, "bangumi").await, None);
    assert_eq!(rig.rows("library_settings")[0]["scraper"], "auto");
    assert_eq!(change(&app, "bangumi", "enable").await.0, 404);
    // TMDB 的只读接口还要用内置插件，所以不动它们的进程。
    assert_eq!(host.calls(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_in_use_is_not_deleted() {
    let (rig, host, app) = start(Seed::default().library(ROOT, "mysite")).await;
    install(&app, &manifest()).await;
    host.calls();
    let expected = json!({ "detail": "Plugin is used by a library" });
    assert_eq!(change(&app, "mysite", "").await, (409, expected));
    assert!(rig.data().join("plugins/mysite/1.0.0").is_dir());
    assert_eq!(host.calls(), Vec::<String>::new());
    let missing = (404, json!({ "detail": "Plugin not found" }));
    for verb in ["enable", "disable", ""] {
        assert_eq!(change(&app, "no_such_plugin", verb).await, missing);
        assert_eq!(change(&app, "..%2F..", verb).await, missing);
    }
}

/// 恢复备份或中途断电之后，host 运行的插件要跟上数据库。
#[tokio::test(flavor = "multi_thread")]
async fn the_host_follows_the_database() {
    let seed = Seed::default()
        .plugin("wanted", "a.wasm")
        .plugin("missing", "a.wasm")
        .plugin("current", "a.wasm")
        .plugin("oldsite", "plugin.py");
    let rig = Rig::new(seed).await;
    for name in ["wanted", "current", "leftover"] {
        let home = rig.data().join("plugins").join(name).join("1.0.0");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("plugin.json"), "{}").unwrap();
    }
    let host = PluginHost::start(&rig);
    host.remember("current", "1.0.0", true);
    host.remember("wanted", "0.9.0", true);
    host.remember("leftover", "1.0.0", true);
    let app = rig.app().await;
    // 按名字处理，`wanted` 是最后一个。
    eventually("the plugins settle", || {
        host.remembered("wanted") == Some(("1.0.0".to_owned(), true))
    })
    .await;
    let row = listed(&app, "missing").await.unwrap();
    assert_eq!(row["error"], "插件文件不存在，请重新上传");
    assert_eq!(
        host.remembered("leftover"),
        Some(("1.0.0".to_owned(), false))
    );
    let expected = [
        "disable leftover",
        "enable missing 1.0.0",
        "enable wanted 1.0.0",
    ];
    assert_eq!(host.calls(), expected);

    rig.edit("UPDATE scraper_plugins SET enabled=0 WHERE name='current'");
    let restored = json!({ "restore_id": "r" });
    rig.world
        .host()
        .emit(EventType::DatabaseRestored, "database", restored);
    eventually("the restored state is applied", || {
        host.remembered("current") == Some(("1.0.0".to_owned(), false))
    })
    .await;
}
