//! TMDB 的只读接口，经 TMDB 插件取数据。上游没有或者出错时返回空结果，与 Python 相同。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use mt_store::pyjson::Value as PyValue;
use mt_store::queries::backdrops::{find_folder_backdrop, parse_tmdb_marker};
use sdk::web::{self, path_int, Failure, Params};
use serde_json::{json, Value};

use crate::fields::member;
use crate::module::Metadata;
use crate::plugin::{Context, TMDB};

type Module = State<Arc<Metadata>>;
type Answer = Result<Response, Failure>;

impl Metadata {
    pub(crate) fn has_token(&self) -> bool {
        let config = self.platform.config().snapshot();
        let is_set = |key: &str| config.string(key).is_some_and(|token| !token.is_empty());
        is_set("tmdb_access_token") || is_set("tmdb_api_key")
    }

    fn check_token(&self) -> Result<(), Failure> {
        let refused = || Failure::text(503, "TMDB not configured");
        self.has_token().then_some(()).ok_or_else(refused)
    }

    /// 出错的原因已经记进日志，这里只当作没有。
    async fn tmdb(&self, kind: &str, args: Value) -> Option<PyValue> {
        let context = Context {
            scraper: TMDB,
            library: "",
            bypass_cache: false,
        };
        let answer = self.plugins.extras(context, kind, args).await;
        answer.ok().flatten().filter(web::is_truthy)
    }

    async fn tmdb_or(&self, empty: Value, kind: &str, args: Value) -> Answer {
        self.check_token()?;
        let answer = self.tmdb(kind, args).await;
        Ok(answer.map_or_else(|| web::json(&empty), |answer| web::value(&answer)))
    }
}

/// 某部电影或剧集的参数。
fn title(id: &str, params: &Params) -> Result<Value, Failure> {
    let media_type = params.string("media_type", "movie");
    Ok(json!({ "tmdb_id": path_int("tmdb_id", id)?, "media_type": media_type }))
}

pub async fn images(State(module): Module, Path(id): Path<String>, params: Params) -> Answer {
    let empty = json!({ "posters": [], "backdrops": [], "logos": [] });
    module.tmdb_or(empty, "images", title(&id, &params)?).await
}

pub async fn videos(State(module): Module, Path(id): Path<String>, params: Params) -> Answer {
    let empty = json!({ "results": [] });
    module.tmdb_or(empty, "videos", title(&id, &params)?).await
}

pub async fn keywords(State(module): Module, Path(id): Path<String>, params: Params) -> Answer {
    let empty = json!({ "keywords": [] });
    module
        .tmdb_or(empty, "keywords", title(&id, &params)?)
        .await
}

pub async fn reviews(State(module): Module, Path(id): Path<String>, mut params: Params) -> Answer {
    let mut args = title(&id, &params)?;
    args["page"] = json!(params.int("page", 1));
    let args = params.finish(args)?;
    let empty = json!({ "results": [], "page": 1, "total_pages": 0, "total_results": 0 });
    module.tmdb_or(empty, "reviews", args).await
}

pub async fn release_dates(State(module): Module, Path(id): Path<String>) -> Answer {
    let args = json!({ "tmdb_id": path_int("tmdb_id", &id)? });
    let empty = json!({ "results": [] });
    module.tmdb_or(empty, "release-dates", args).await
}

pub async fn person(State(module): Module, Path(id): Path<String>) -> Answer {
    let args = json!({ "person_id": path_int("person_id", &id)? });
    module.check_token()?;
    let person = module.tmdb("person", args).await;
    let person = person.ok_or_else(|| Failure::text(404, "Person not found"))?;
    Ok(web::value(&person))
}

pub async fn person_credits(State(module): Module, Path(id): Path<String>) -> Answer {
    let args = json!({ "person_id": path_int("person_id", &id)? });
    let empty = json!({ "cast": [], "crew": [] });
    module.tmdb_or(empty, "person-credits", args).await
}

pub async fn person_images(State(module): Module, Path(id): Path<String>) -> Answer {
    let args = json!({ "person_id": path_int("person_id", &id)? });
    let empty = json!({ "profiles": [] });
    module.tmdb_or(empty, "person-images", args).await
}

pub async fn season_images(
    State(module): Module,
    Path((series, season)): Path<(String, String)>,
) -> Answer {
    let args = json!({
        "series_id": path_int("series_id", &series)?,
        "season_num": path_int("season_num", &season)?,
    });
    let empty = json!({ "posters": [] });
    module.tmdb_or(empty, "season-images", args).await
}

pub async fn episode_images(
    State(module): Module,
    Path((series, season, episode)): Path<(String, String, String)>,
) -> Answer {
    let args = json!({
        "series_id": path_int("series_id", &series)?,
        "season_num": path_int("season_num", &season)?,
        "ep_num": path_int("ep_num", &episode)?,
    });
    let empty = json!({ "stills": [] });
    module.tmdb_or(empty, "episode-images", args).await
}

/// 目录页的背景图和标题图。
pub async fn folder_backdrops(State(module): Module, params: Params) -> Answer {
    module.check_token()?;
    let [path, library] = ["path", "media_root"].map(|key| params.string(key, ""));
    let read = module
        .database
        .read(move |store| find_folder_backdrop(store.connection(), &path, &library));
    let title = read.await?.and_then(|row| match row.tmdb_id {
        Some(id) if id != 0 => {
            let media_type = row.tmdb_type.filter(|kind| !kind.is_empty());
            Some((id, media_type.unwrap_or_else(|| "movie".to_owned())))
        }
        _ => parse_tmdb_marker(&row.folder_levels.unwrap_or_default()),
    });
    let mut images = None;
    if let Some((id, media_type)) = title {
        let args = json!({ "tmdb_id": id, "media_type": media_type });
        images = module.tmdb("images", args).await;
    }
    let list = |key: &str| {
        let list = images.as_ref().and_then(|images| member(images, key));
        list.cloned().unwrap_or_else(|| PyValue::Array(Vec::new()))
    };
    let found = ["backdrops", "logos"].map(|key| (key, list(key)));
    Ok(web::value(&PyValue::object(found)))
}
