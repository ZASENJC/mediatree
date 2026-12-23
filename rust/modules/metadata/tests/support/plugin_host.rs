//! host 的插件接口替身，放在 `FakeHost` 前面，其他请求原样转给它。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use sdk::InternalClient;
use serde_json::{json, Value};

use super::Rig;

#[derive(Clone)]
pub struct PluginHost {
    state: Arc<Mutex<State>>,
    directory: PathBuf,
}

#[derive(Default)]
struct State {
    /// 名字对应版本和是否启用。
    plugins: BTreeMap<String, (String, bool)>,
    calls: Vec<String>,
    refusals: BTreeMap<String, (u16, &'static str, String)>,
    is_answer_lost: bool,
    is_starting: bool,
    report: Option<(&'static str, String)>,
}

impl PluginHost {
    /// 要在挂载模块之前调用。
    pub fn start(rig: &Rig) -> Self {
        let mut context = rig.world.context(1);
        let socket = context.host_socket.clone().unwrap();
        let moved = socket.with_extension("real");
        std::fs::rename(&socket, &moved).unwrap();
        context.host_socket = Some(moved);
        let real = InternalClient::from_context(&context).unwrap();
        let host = Self {
            state: Arc::default(),
            directory: rig.data().join("plugins"),
        };
        let forward = move |request: Request| {
            let real = real.clone();
            async move {
                match real.send(request).await {
                    Ok(response) => response,
                    Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
                }
            }
        };
        let (list, command) = (host.clone(), host.clone());
        let router = Router::new()
            .route("/internal/plugins", get(move || async move { list.list() }))
            .route(
                "/internal/plugins/{name}/{verb}",
                post(
                    move |Path((name, verb)): Path<(String, String)>, body: String| async move {
                        command.command(&name, &verb, &body)
                    },
                ),
            )
            .fallback(forward);
        let listener = tokio::net::UnixListener::bind(socket).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        host
    }

    fn state<T>(&self, with: impl FnOnce(&mut State) -> T) -> T {
        with(&mut self.state.lock().unwrap())
    }

    /// host 记得的插件。
    pub fn remember(&self, name: &str, version: &str, enabled: bool) {
        let plugin = (version.to_owned(), enabled);
        self.state(|state| state.plugins.insert(name.to_owned(), plugin));
    }

    pub fn remembered(&self, name: &str) -> Option<(String, bool)> {
        self.state(|state| state.plugins.get(name).cloned())
    }

    /// 之后的 `verb` 都不照做；`None` 恢复正常。
    pub fn refuse(&self, verb: &str, answer: Option<(u16, &'static str, &str)>) {
        self.state(|state| match answer {
            Some((status, code, detail)) => {
                let answer = (status, code, detail.to_owned());
                state.refusals.insert(verb.to_owned(), answer);
            }
            None => drop(state.refusals.remove(verb)),
        });
    }

    /// `true` 时命令照做，但答复送不到。
    pub fn lose_answers(&self, lose: bool) {
        self.state(|state| state.is_answer_lost = lose);
    }

    /// 之后各插件都处于这个状态，附带原因；`None` 恢复正常。
    pub fn report(&self, report: Option<(&'static str, &str)>) {
        let report = report.map(|(state, reason)| (state, reason.to_owned()));
        self.state(|state| state.report = report);
    }

    /// 收到的命令，例如 `enable mysite 1.0.0`。
    pub fn calls(&self) -> Vec<String> {
        self.state(|state| std::mem::take(&mut state.calls))
    }

    fn list(&self) -> Json<Value> {
        let mut plugins = self.state(|state| state.plugins.clone());
        plugins.retain(|name, _| self.directory.join(name).exists());
        let (state, error) = self.state(|state| match &state.report {
            Some((state, reason)) => (*state, Some(reason.clone())),
            // 先启动，下一次查看时就绪。
            None if std::mem::take(&mut state.is_starting) => ("starting", None),
            None => ("ready", None),
        });
        let plugins = plugins.into_iter().map(|(name, (version, enabled))| {
            let state = enabled.then_some(state);
            json!({ "name": name, "module": format!("plugin-{name}"), "builtin": false,
                "enabled": enabled, "version": version, "versions": [version],
                "state": state, "error": error })
        });
        let builtin = json!({ "name": "tmdb", "module": "plugin-tmdb", "builtin": true,
            "enabled": true, "version": "0.0.0", "versions": ["0.0.0"], "state": state,
            "error": error });
        let plugins: Vec<_> = plugins.chain([builtin]).collect();
        Json(json!({ "plugins": plugins }))
    }

    fn command(&self, name: &str, verb: &str, body: &str) -> Response {
        let body: Value = serde_json::from_str(body).unwrap_or_default();
        let version = body["version"].as_str().unwrap_or_default();
        let call = format!("{verb} {name} {version}").trim_end().to_owned();
        let refusal = self.state(|state| {
            state.calls.push(call);
            state.refusals.get(verb).cloned()
        });
        let refuse = |status: u16, code: &str, detail: &str| {
            let status = StatusCode::from_u16(status).unwrap();
            (status, Json(json!({ "code": code, "detail": detail }))).into_response()
        };
        if let Some((status, code, detail)) = refusal {
            return refuse(status, code, &detail);
        }
        let home = self.directory.join(name);
        match verb {
            "install" => {
                let staged = body["staged"].as_str().unwrap();
                let staged = self.directory.join(".staging").join(staged);
                let text = std::fs::read(staged.join("plugin.json")).unwrap();
                let manifest: Value = serde_json::from_slice(&text).unwrap();
                let version = manifest["version"].as_str().unwrap();
                let _ = std::fs::remove_dir_all(home.join(version));
                std::fs::create_dir_all(&home).unwrap();
                std::fs::rename(staged, home.join(version)).unwrap();
                self.remember(name, version, false);
            }
            "enable" if home.join(version).join("plugin.json").is_file() => {
                self.remember(name, version, true);
                self.state(|state| state.is_starting = true);
            }
            "disable" if self.remembered(name).is_some() => {
                let (version, _) = self.remembered(name).unwrap();
                self.remember(name, &version, false);
            }
            "refresh" => {
                if !home.exists() {
                    self.state(|state| state.plugins.remove(name));
                }
            }
            _ => return refuse(404, "plugin_not_found", &format!("没有安装插件 {name}")),
        }
        if self.state(|state| state.is_answer_lost) {
            return StatusCode::BAD_GATEWAY.into_response();
        }
        Json(json!({})).into_response()
    }
}
