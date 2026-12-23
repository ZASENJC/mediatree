use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::extract::Json;
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use axum::Router;
use sdk::testkit::FakeHost;
use serde_json::{json, Value};

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

pub struct Plugins {
    calls: Calls,
    directory: PathBuf,
    /// 每个插件替身的代次，全局不重复。
    generations: Mutex<BTreeMap<String, u64>>,
}

/// `{"ok": true}` 应答。
pub fn found(value: impl Into<Value>) -> Response {
    let value: Value = value.into();
    axum::Json(json!({ "ok": true, "value": value })).into_response()
}

pub fn nothing() -> Response {
    found(Value::Null)
}

pub fn fail(code: &str, message: &str) -> Response {
    axum::Json(json!({ "ok": false, "code": code, "message": message })).into_response()
}

/// `resolve` 的结果。
pub fn resolved(fields: Value, exact: bool, matched: bool) -> Response {
    let mut fields = fields;
    for list in ["cast", "crew", "studios"] {
        if fields.get(list).is_none() {
            fields[list] = json!([]);
        }
    }
    found(json!({ "fields": fields, "exact-match": exact, "search-match-passed": matched }))
}

impl Plugins {
    pub fn new(directory: &Path) -> Self {
        Self {
            calls: Calls::default(),
            directory: directory.to_owned(),
            generations: Mutex::default(),
        }
    }

    /// 模块发给各插件的调用，按到达顺序。
    pub fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }

    /// 替身的 socket 只按 `scraper` 和代次命名，几个插件会撞名，所以逐次加代次直到不重复。
    fn mount(&self, host: &FakeHost, name: &str, router: &Router) {
        let mut generations = self.generations.lock().unwrap();
        let first = generations.get(name).map_or(1, |generation| generation + 1);
        let last = generations
            .values()
            .max()
            .map_or(1, |generation| generation + 1);
        for generation in first..=last {
            let file = format!("scraper-{generation}.cap.sock");
            let (socket, aside) = (self.directory.join(file), self.directory.join("aside"));
            let taken = fs::rename(&socket, &aside).is_ok();
            host.provide(&format!("scraper.{name}@1"), router.clone());
            if generation < last {
                fs::remove_file(&socket).unwrap();
            }
            if taken {
                fs::rename(&aside, &socket).unwrap();
            }
        }
        generations.insert(name.to_owned(), last);
    }

    /// 停掉插件 `name`，之后可以再提供。
    pub fn withdraw(&self, host: &FakeHost, name: &str) {
        host.withdraw(&format!("scraper.{name}@1"));
        if let Some(generation) = self.generations.lock().unwrap().remove(name) {
            let file = format!("scraper-{generation}.cap.sock");
            fs::remove_file(self.directory.join(file)).unwrap();
        }
    }

    /// 某个插件收到的某种调用。
    pub fn calls_of(&self, plugin: &str, op: &str) -> Vec<Value> {
        let calls = self.calls().into_iter();
        calls
            .filter(|(name, call)| name == plugin && call["op"] == op)
            .map(|(_, call)| call)
            .collect()
    }

    /// 由 `answer` 充当插件 `name`。
    pub fn provide<F, Fut>(&self, host: &FakeHost, name: &str, answer: F)
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response> + Send + 'static,
    {
        let (calls, plugin) = (Arc::clone(&self.calls), name.to_owned());
        let answer = Arc::new(answer);
        let handler = move |Json(call): Json<Value>| {
            calls.lock().unwrap().push((plugin.clone(), call.clone()));
            answer(call)
        };
        let router = Router::new().route("/internal/scraper/call", post(handler));
        self.mount(host, name, &router);
    }

    /// 同 [`Plugins::provide`]，返回 `None` 的调用按录制回答。
    pub fn script<F>(&self, host: &FakeHost, name: &'static str, answer: F)
    where
        F: Fn(&Value) -> Option<Response> + Send + Sync + 'static,
    {
        self.provide(host, name, move |call| {
            let answer = answer(&call);
            async move { answer.unwrap_or_else(|| recorded(name, &call)) }
        });
    }

    /// 内置插件按 `fixtures/plugin_answers.jsonl` 回答，那是真实插件对
    /// `fixtures/upstream` 的应答。没录过的调用让测试失败。
    pub fn replay(&self, host: &FakeHost) {
        for name in ["tmdb", "bangumi", "javdatabase"] {
            self.script(host, name, |_| None);
        }
    }
}

fn recorded(plugin: &str, call: &Value) -> Response {
    tokio::task::block_in_place(|| axum::Json(tape().answer(plugin, call)).into_response())
}

fn tape() -> &'static Tape {
    static TAPE: std::sync::OnceLock<Tape> = std::sync::OnceLock::new();
    TAPE.get_or_init(Tape::load)
}

/// 设 `MT_RECORD_PLUGINS=<目录>` 时改为调用真实插件并补录，目录里要有
/// `bin/plugin-runner` 和 `plugins/<名字>/plugin.json`。
struct Tape {
    answers: Mutex<BTreeMap<String, Value>>,
    record: Option<PathBuf>,
    runners: Mutex<BTreeMap<String, Child>>,
}

impl Tape {
    fn path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugin_answers.jsonl")
    }

    fn load() -> Self {
        let text = fs::read_to_string(Self::path()).unwrap_or_default();
        let answers = text.lines().map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            (row["call"].to_string(), row["answer"].take())
        });
        Self {
            answers: Mutex::new(answers.collect()),
            record: std::env::var_os("MT_RECORD_PLUGINS").map(PathBuf::from),
            runners: Mutex::default(),
        }
    }

    fn answer(&self, plugin: &str, call: &Value) -> Value {
        let mut call = json!({ "plugin": plugin, "request": call });
        // 是否绕过缓存不影响录制的答案。
        call["request"]["ctx"]["bypass_cache"] = json!(false);
        let key = call.to_string();
        let mut answers = self.answers.lock().unwrap();
        if let Some(answer) = answers.get(&key) {
            return answer.clone();
        }
        let Some(tools) = &self.record else {
            drop(answers);
            panic!("no recorded answer for {key}");
        };
        let answer = self.ask(tools, plugin, &call["request"]);
        answers.insert(key, answer.clone());
        let rows = answers.iter().map(|(call, answer)| {
            let call: Value = serde_json::from_str(call).unwrap();
            format!("{}\n", json!({ "call": call, "answer": answer }))
        });
        fs::write(Self::path(), rows.collect::<String>()).unwrap();
        answer
    }

    fn ask(&self, tools: &Path, plugin: &str, request: &Value) -> Value {
        let mut runners = self.runners.lock().unwrap();
        let child = runners.entry(plugin.to_owned()).or_insert_with(|| {
            Command::new(tools.join("bin/plugin-runner"))
                .arg("--builtin")
                .arg("--manifest")
                .arg(tools.join("plugins").join(plugin).join("plugin.json"))
                .arg("--config-file")
                .arg(tools.join("tmdb.conf"))
                .env(
                    "MT_NET_REPLAY_DIR",
                    super::repository().join("fixtures/upstream"),
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        });
        writeln!(child.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut line = String::new();
        // 一问一答，缓冲里不会有多余的内容。
        let mut output = BufReader::new(child.stdout.as_mut().unwrap());
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}
