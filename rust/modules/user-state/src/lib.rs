//! 播放进度与最近观看。约束见 `README.md`。

#![forbid(unsafe_code)]

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use mt_store::pyjson::Value;
use mt_store::queries::{get_movie_detail, get_progress, get_recent_watched};
use mt_store::row::Row;
use sdk::web::{self, is_truthy, path_int, Failure, JsonObject, Params};
use sdk::{
    CommandName, Database, EventType, Module, ModuleManifest, ModuleRoutes, Platform, Routes,
};
use serde_json::json;

/// 看到这里之后才值得生成续播截图（`CONTINUE_WATCHING_MIN_SECONDS`）。
const SNAPSHOT_AFTER_SECONDS: f64 = 60.0;

type Shared = State<Arc<UserState>>;
type Answer = Result<Response, Failure>;

/// 用户状态模块。
#[derive(Debug)]
pub struct UserState {
    manifest: ModuleManifest,
    platform: Platform,
    database: Database,
}

impl UserState {
    /// 打开数据库。清单无效或数据库读不了时返回原因。
    pub fn new(platform: Platform) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let database =
            Database::open(platform.context(), &manifest).map_err(|error| error.to_string())?;
        Ok(Self {
            manifest,
            platform,
            database,
        })
    }
}

impl Module for UserState {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("user_state.progress.get", progress)
            .add("user_state.progress.save", save_progress)
            .add("user_state.recent_watched", recent_watched)
            .finish()
    }
}

async fn progress(State(module): Shared, Path(movie_id): Path<String>) -> Answer {
    let movie_id = path_int("movie_id", &movie_id)?;
    let progress = module
        .database
        .read(move |store| get_progress(store.connection(), movie_id))
        .await?;
    Ok(web::value(&progress.to_value()))
}

async fn recent_watched(State(module): Shared, mut params: Params) -> Answer {
    let media_root = params.string("media_root", "");
    let limit = params.int("limit", 200);
    let offset = params.int("offset", 0);
    params.finish(())?;
    let page = module
        .database
        .read(move |store| get_recent_watched(store.connection(), &media_root, limit, offset))
        .await?;
    Ok(web::value(&page.to_value()))
}

/// storaged 提交之后才回答，所以得到确认的进度不会因为本模块重启而丢失。
///
/// 请求里的 `stopped` 不起作用，与 Python 相同（DIFF-022）。
async fn save_progress(
    State(module): Shared,
    Path(movie_id): Path<String>,
    body: JsonObject,
) -> Answer {
    let movie_id = path_int("movie_id", &movie_id)?;
    let position = match body.get("position") {
        None => 0.0,
        Some(value) => seconds(value)?,
    };
    let mut args = json!({ "movie_id": movie_id, "position": position });
    if let Some(value) = body.get("duration").filter(|value| **value != Value::Null) {
        args["duration"] = json!(seconds(value)?);
    }
    let command = CommandName::UserStateSaveProgressWithWatched.as_str();
    let saved = module.platform.storage().command(command, args).await?;
    let saved = saved.result;
    if body.truthy("snapshot").is_some() {
        module.request_snapshot(movie_id, &saved).await;
    }
    Ok(web::json(&saved))
}

impl UserState {
    /// 请封面模块生成续播截图。进度已经存好，这里失败只记日志。
    async fn request_snapshot(&self, movie_id: i64, saved: &serde_json::Value) {
        let position = saved["position"].as_f64().unwrap_or(0.0);
        if saved["ok"] != true || saved["played"] != false || position <= SNAPSHOT_AFTER_SECONDS {
            return;
        }
        let movie = self
            .database
            .read(move |store| get_movie_detail(store.connection(), movie_id))
            .await;
        let movie = match movie {
            Ok(movie) => movie.filter(uses_snapshot),
            Err(error) => {
                tracing::warn!(movie_id, %error, "读不到影片，没有请求续播截图");
                return;
            }
        };
        let Some(movie) = movie else {
            return;
        };
        let key = format!("library:{}", movie.text("media_root").unwrap_or(""));
        let mut data = json!({ "movie_id": movie_id, "position": position, "played": false });
        if let Some(duration) = saved["duration"].as_f64() {
            data["duration"] = json!(duration);
        }
        let events = self.platform.events();
        let kind = EventType::PlaybackProgressSaved;
        if let Err(error) = events.publish(kind, key, data).await {
            tracing::warn!(movie_id, %error, "进度已保存，但没能请求续播截图");
        }
    }
}

/// `should_use_continue_snapshot`：特殊集和剧集不用，剧集有自己的单集剧照。
fn uses_snapshot(movie: &Row) -> bool {
    let present = |column| !matches!(movie.get(column), None | Some(Value::Null));
    movie.text("content_role") != Some("special")
        && movie.text("tmdb_type") != Some("tv")
        && !present("tmdb_episode")
        && !present("episode_number")
}

/// `float(value or 0)`。Python 对转不了的值抛异常回 500，这里回 400（DIFF-052）。
fn seconds(value: &Value) -> Result<f64, Failure> {
    let number = match value {
        value if !is_truthy(value) => Some(0.0),
        Value::Bool(_) => Some(1.0),
        Value::String(text) => text.trim().parse().ok(),
        value => value.as_f64(),
    };
    // 字符串可以写出无穷大和 NaN，它们不是有效的时间，也写不进命令的 JSON。
    number
        .filter(|number: &f64| number.is_finite())
        .ok_or_else(|| Failure::text(400, "播放进度和时长必须是数字"))
}
