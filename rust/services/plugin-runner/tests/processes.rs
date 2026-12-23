//! The two binaries, started the way the host and a plugin developer start them.

mod support;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sdk::testkit::{ModuleProcess, TestWorld};
use serde_json::{json, Value};

const RUNNER: &str = env!("CARGO_BIN_EXE_mt-plugin-runner");

async fn world(component: &Path) -> TestWorld {
    let (manifest, _) = support::hello();
    TestWorld::new("plugin-hello")
        .await
        .with_env("MT_PLUGIN_ID", "hello")
        .with_env("MT_PLUGIN_MANIFEST", manifest)
        .with_env("MT_PLUGIN_WASM", component)
}

async fn call(module: &ModuleProcess, query: &str) -> (StatusCode, Value) {
    let body = json!({ "op": "search", "query": query, "limit": 1 });
    let request = Request::post("/internal/scraper/call")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()));
    let reply = module.send(request.unwrap()).await;
    (reply.status, reply.json())
}

async fn drain(module: &ModuleProcess) -> Value {
    let request = Request::post("/internal/drain").body(Body::empty());
    module.send(request.unwrap()).await.json()["inflight"].clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_module_answers_calls_and_finishes_them_while_draining() {
    let world = world(&support::hello().1).await;
    let mut module = world.spawn(RUNNER, 1);
    module.wait_ready().await;

    let (status, answer) = call(&module, "x").await;
    assert_eq!((status, &answer["ok"]), (StatusCode::OK, &json!(true)));
    assert_eq!(answer["value"][0]["source-id"], "0");
    let (status, answer) = call(&module, "err:rate-limited").await;
    let limited = json!({
        "ok": false, "code": "rate-limited", "message": "上游限流，建议 7 秒后重试",
    });
    assert_eq!((status, answer), (StatusCode::OK, limited));

    let later = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(drain(&module).await, 1);
        let (status, answer) = call(&module, "late").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(answer["code"], "module_unavailable");
    };
    let ((status, answer), ()) = tokio::join!(call(&module, "slow:1000"), later);
    assert_eq!((status, &answer["ok"]), (StatusCode::OK, &json!(true)));
    assert_eq!(drain(&module).await, 0);
    assert!(module.terminate().await.success());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_module_follows_the_hosts_configuration() {
    let world = world(&support::hello().1).await;
    world.host().set_config("hello.api_key", json!("first"));
    let mut module = world.spawn(RUNNER, 1);
    module.wait_ready().await;
    let sees = |key: &'static str| {
        let module = &module;
        async move {
            let expected = format!("cfg: hello.api_key -> Some({key:?})");
            call(module, "cfg:hello.api_key").await.1["message"] == expected
        }
    };
    // Ready means the configuration is there already.
    assert!(sees("first").await);
    world.host().set_config("hello.api_key", json!("second"));
    let changed = async {
        while !sees("second").await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let changed = tokio::time::timeout(Duration::from_secs(10), changed).await;
    assert!(changed.is_ok(), "{}", module.logs());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_module_exits_when_its_plugin_cannot_be_loaded() {
    let directory = tempfile::tempdir().unwrap();
    let component = directory.path().join("broken.wasm");
    std::fs::write(&component, "(component)").unwrap();
    let world = world(&component).await;
    let mut module = world.spawn(RUNNER, 1);
    assert!(!module.wait_exit().await.success());
    let logs = module.logs();
    assert!(logs.contains("插件接口与宿主不兼容"), "{logs}");
}

#[test]
fn a_manifest_cannot_forge_a_second_error() {
    let directory = tempfile::tempdir().unwrap();
    let manifest = directory.path().join("plugin.json");
    let id = "x\nplugin-runner: forged";
    std::fs::write(
        &manifest,
        serde_json::json!({ "id": id, "entry": "x" }).to_string(),
    )
    .unwrap();
    for program in [RUNNER, env!("CARGO_BIN_EXE_plugin-runner")] {
        let (accepted, _, said) = self_check(program, &["--manifest", path(&manifest)]);
        assert!(!accepted);
        assert_eq!(
            said,
            "plugin-runner: 插件 id `x\\nplugin-runner: forged` 无效\n"
        );
    }
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Whether `program` accepts the plugin, and its output. It has no environment to rely on.
fn self_check(program: &str, arguments: &[&str]) -> (bool, String, String) {
    let output = Command::new(program)
        .env_clear()
        .arg("--self-check")
        .args(arguments)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    let accepted = output.status.success();
    (accepted, text(output.stdout), text(output.stderr))
}

#[test]
fn the_supervised_program_checks_a_plugin_without_serving_it() {
    let (manifest, component) = support::hello();
    let arguments = ["--manifest", path(&manifest), "--wasm", path(&component)];
    let (accepted, description, _) = self_check(RUNNER, &arguments);
    assert!(accepted);
    let description: Value = serde_json::from_str(&description).unwrap();
    assert_eq!(description["builtin"], false);

    let nowhere = ["--manifest", path(&manifest), "--wasm", "/nonexistent"];
    let (accepted, _, said) = self_check(RUNNER, &nowhere);
    assert!(!accepted && said.starts_with("plugin-runner: "), "{said}");
}

/// Starts the command line with `arguments` in the time zone `tz` and sends `requests`.
fn ask(tz: &str, arguments: &[&str], requests: &[&str]) -> Vec<Value> {
    let (manifest, component) = support::hello();
    let mut child = Command::new(env!("CARGO_BIN_EXE_plugin-runner"))
        .arg("--manifest")
        .arg(manifest)
        .arg("--wasm")
        .arg(component)
        .args(arguments)
        .env("TZ", tz)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(requests.join("\n").as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    let answers = output.lines().map(serde_json::from_str);
    answers.collect::<Result<_, _>>().unwrap()
}

#[test]
fn the_command_line_answers_one_line_per_request() {
    let requests = [
        r#"{"op":"describe"}"#,
        r#"{"op":"search","ctx":{"scraper_name":"hello"},"query":"q"}"#,
        r#"{"op":"detail","source_id":"missing"}"#,
        r#"{"op":"resolve","input":{"search_name":"s","mode":"full"}}"#,
        r#"{"op":"episodes","source_id":"1"}"#,
        r#"{"op":"extras","kind":"k","args_json":"{\"a\":1}"}"#,
        r#"{"op":"explode"}"#,
        r#"{"op":"resolve"}"#,
        "not json",
        r#"{"op":"shutdown"}"#,
    ];
    let answers = ask("UTC", &["--id", "renamed", "--builtin"], &requests);
    assert_eq!(answers.len(), requests.len());
    assert_eq!(answers[0]["value"]["id"], "renamed");
    assert_eq!(answers[0]["value"]["builtin"], true);
    assert_eq!(answers[1]["value"].as_array().unwrap().len(), 10);
    assert_eq!(answers[2], json!({ "ok": true, "value": null }));
    assert_eq!(answers[3]["value"]["exact-match"], true);
    assert_eq!(answers[4]["value"][2]["season"], 1);
    assert_eq!(answers[4]["value"][2]["cast"], json!([]));
    assert_eq!(answers[5]["value"]["args"]["a"], 1);
    assert_eq!(answers[6]["message"], "未知 op `explode`");
    for refused in &answers[6..9] {
        assert_eq!(refused["code"], "invalid-input");
    }
    assert_eq!(answers[9], json!({ "ok": true }));
}

// DIFF-059: Python compared a UTC timestamp with local time, so entries expired hours early
// east of Greenwich and hours late west of it.
#[test]
fn cached_values_expire_at_the_same_moment_in_every_time_zone() {
    const TTL: u64 = 3600;
    let directory = tempfile::tempdir().unwrap();
    let arguments = ["--cache-dir", directory.path().to_str().unwrap()];
    let get = r#"{"op":"search","query":"get:k"}"#;
    for tz in ["Asia/Shanghai", "UTC", "America/Los_Angeles"] {
        for (age, value) in [(TTL - 60, r#"Some("\"payload\"")"#), (TTL + 60, "None")] {
            let put = json!({ "op": "search", "query": format!("ttl:k={TTL}") });
            ask(tz, &arguments, &[&put.to_string()]);
            backdate(&directory.path().join("hello"), age);
            let answer = ask(tz, &arguments, &[get]);
            let expected = format!("get: k -> {value}");
            assert_eq!(answer[0]["message"], expected, "{tz}, {age} s old");
        }
    }
}

/// Makes the only entry in `cache` look as if it had been stored `age` seconds ago.
fn backdate(cache: &Path, age: u64) {
    let mut files = std::fs::read_dir(cache)
        .unwrap()
        .map(|file| file.unwrap().path());
    let path = files
        .find(|path| path.extension().is_some_and(|it| it == "json"))
        .unwrap();
    let mut entry: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let stored_at = entry["stored_at"].as_u64().unwrap() - age;
    let expires = stored_at + entry["ttl_secs"].as_u64().unwrap();
    entry["stored_at"] = stored_at.into();
    std::fs::write(&path, entry.to_string()).unwrap();
    let file = std::fs::File::options().append(true).open(&path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(expires))
        .unwrap();
}
