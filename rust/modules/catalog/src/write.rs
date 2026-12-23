//! 写路由：校验顺序和错误文字与 Python 相同，写库交给 storaged 的命令。

use std::time::Duration;

use axum::extract::{Path, State};
use mt_store::pyjson::Value;
use sdk::web::{self, is_truthy, path_int, to_json, Failure, JsonObject};
use sdk::{CommandName, ErrorCode, EventType, Scope, StorageError};
use serde_json::{json, Map, Value as Json};

use crate::read::{specials, Answer, Module};
use crate::Catalog;

/// 扫描按批次持有库租约，每批很短；等不到就回 409。
const LEASE_WAIT: Duration = Duration::from_secs(20);

impl Catalog {
    async fn run(&self, command: CommandName, args: Json) -> Result<Json, Failure> {
        let storage = self.platform.storage();
        Ok(storage.command(command.as_str(), args).await?.result)
    }

    /// 写入已经提交，事件发不出去只记日志：报错会让用户以为没存上。
    async fn announce(&self, kind: EventType, media_root: &str, data: Json) {
        let key = format!("library:{media_root}");
        if let Err(error) = self.platform.events().publish(kind, key, data).await {
            tracing::warn!(event = %kind, media_root, %error, "写入已保存，但事件没有发出");
        }
    }
}

fn done() -> Answer {
    Ok(web::json(&json!({ "ok": true })))
}

/// 媒体库一次全部存好，再存令牌（DIFF-102）。两步都可以重复执行，
/// 都成功才宣布设置完成，所以任一步失败后重新提交即可。
pub async fn setup_save(State(module): Module, body: JsonObject) -> Answer {
    let token = tmdb_token(&body)?;
    let libraries = body.get("libraries").map_or_else(|| json!([]), to_json);
    let missing_root = libraries.as_array().and_then(|libraries| {
        let named = |library: &Json| {
            library["media_root"]
                .as_str()
                .is_some_and(|r| !r.is_empty())
        };
        libraries.iter().position(|library| !named(library))
    });
    if let Some(index) = missing_root {
        let detail = format!("第 {} 个媒体库没有选择目录，设置没有保存", index + 1);
        return Err(Failure::text(400, detail));
    }
    let args = json!({ "libraries": libraries });
    let storage = module.platform.storage();
    let saved = storage
        .command(CommandName::CatalogSetupSave.as_str(), args)
        .await
        .map_err(setup_failure)?
        .result;
    if let Some(token) = token {
        let config = module.platform.config();
        config.save_tmdb_token(&token).await.map_err(|error| {
            tracing::error!(%error, "TMDB 令牌没有保存");
            Failure::text(503, "媒体库已保存，但 TMDB 令牌没有保存，请重新提交")
        })?;
    }
    let media_root = sdk::libraries::media_root(&module.platform);
    let data = json!({ "media_root": media_root, "libraries": saved["libraries"] });
    module
        .announce(EventType::SetupCompleted, &media_root, data)
        .await;
    Ok(web::json(&json!({ "ok": true, "scan_started": true })))
}

/// 没有填写时为 `None`，已保存的令牌不变。
fn tmdb_token(body: &JsonObject) -> Result<Option<String>, Failure> {
    let given = ["tmdb_access_token", "tmdb_token"]
        .into_iter()
        .find_map(|key| body.truthy(key));
    let Some(given) = given else {
        return Ok(None);
    };
    let token = given
        .as_str()
        .ok_or_else(|| Failure::text(400, "TMDB 令牌格式不正确，设置没有保存"))?
        .trim();
    let bare = token.strip_prefix("Bearer ").unwrap_or(token).trim();
    Ok((!token.is_empty()).then(|| bare.to_owned()))
}

fn setup_failure(error: StorageError) -> Failure {
    match &error {
        StorageError::Rejected { code, .. } if code == ErrorCode::InvalidArguments.as_str() => {
            tracing::warn!(%error, "首次设置的内容无效");
            Failure::text(400, "媒体库设置有误，没有保存，请检查后重新提交")
        }
        StorageError::Rejected { .. } if !error.is_transient() => {
            tracing::error!(%error, "首次设置没有保存");
            Failure::text(500, "媒体库设置没有保存，请重新提交")
        }
        _ => error.into(),
    }
}

pub async fn library_settings(State(module): Module, body: JsonObject) -> Answer {
    let requested = body.string("media_root").unwrap_or_default();
    if requested.is_empty() {
        return Err(Failure::text(400, "media_root required"));
    }
    let libraries = module.libraries().await;
    let canonical = libraries.canonical(&requested).await;
    let media_root = canonical.unwrap_or(requested);

    let mut args = Map::from_iter([("media_root".to_owned(), json!(media_root))]);
    for key in ["scraper", "password_hash"] {
        args.extend(
            body.truthy(key)
                .map(|value| (key.to_owned(), to_json(value))),
        );
    }
    // 没有传和传了 null 在 Python 里含义不同，原样转交。
    for key in ["tmdb_key", "enabled"] {
        args.extend(body.get(key).map(|value| (key.to_owned(), to_json(value))));
    }
    module
        .run(CommandName::CatalogLibrarySettingsSave, args.into())
        .await?;

    // 用请求里的名字而不是归一后的：内置刮削器全部停用时会归一成 `none`，
    // 而订阅者看到 `none` 就清空刮削数据，Python 只在用户自己选了 `none` 时才清。
    let scraper = body
        .string("scraper")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let scraper = if scraper.is_empty() { "auto" } else { &scraper };
    let data = json!({ "media_root": media_root, "scraper": scraper });
    module
        .announce(EventType::LibrarySettingsChanged, &media_root, data)
        .await;
    done()
}

pub async fn folder_edit(State(module): Module, body: JsonObject) -> Answer {
    let folder = folder(&body)?;
    let media_root = module.enabled_library(&text(&body, "media_root")).await?;
    let mut fields = Map::new();
    if let Some(Value::Object(given)) = body.get("fields") {
        let editable = |name: &str| matches!(name, "title" | "release_date" | "duration");
        let wanted = given
            .iter()
            .filter(|(name, value)| editable(name) && is_truthy(value));
        for (name, value) in wanted {
            fields.insert(name.clone(), edited(name, value)?);
        }
    }
    if fields.is_empty() {
        return Err(Failure::text(400, "No fields to update"));
    }
    let args = json!({ "folder_levels": folder, "media_root": media_root, "fields": fields });
    module.run(CommandName::CatalogFolderEdit, args).await?;
    done()
}

pub async fn folder_delete(State(module): Module, body: JsonObject) -> Answer {
    let folder = folder(&body)?;
    let media_root = module.enabled_library(&text(&body, "media_root")).await?;
    let scope = Scope::library(&media_root).map_err(|error| {
        tracing::error!(media_root, %error, "媒体库路径不能用作租约范围");
        Failure::internal()
    })?;
    let args = json!({ "folder_levels": folder, "media_root": media_root });
    let storage = module.platform.storage();
    let response = storage
        .with_lease(&scope, LEASE_WAIT, |lease| async move {
            let name = CommandName::CatalogFolderDelete.as_str();
            lease.command(name, args).await
        })
        .await?;
    let deleted = &response.result["deleted"];
    Ok(web::json(&json!({ "ok": true, "deleted": deleted })))
}

pub async fn folder_watched(State(module): Module, body: JsonObject) -> Answer {
    let folder = folder(&body)?;
    let mut media_root = text(&body, "media_root");
    if !media_root.is_empty() {
        media_root = module.enabled_library(&media_root).await?;
    }
    let args = json!({
        "folder_levels": folder,
        "media_root": media_root,
        "tag": "watched",
        "add": body.get("watched").is_none_or(is_truthy),
    });
    module
        .run(CommandName::CatalogFolderSetWatched, args)
        .await?;
    done()
}

pub async fn folder_specials(State(module): Module, body: JsonObject) -> Answer {
    let folder = folder(&body)?;
    let media_root = module.enabled_library(&text(&body, "media_root")).await?;
    let args = json!({
        "media_root": media_root,
        "folder_levels": folder,
        "show_specials": body.truthy("show_specials").is_some(),
    });
    module
        .run(CommandName::CatalogFolderSpecialsSet, args)
        .await?;
    specials(&module, folder, media_root, false).await
}

/// 可以存进 `name` 列的值，`null` 清空。时长里的文字在 Python 版里会让详情页报 500，
/// 所以数字列只收数字和写成数字的字符串（DIFF-132）。
fn edited(name: &str, value: &Value) -> Result<Json, Failure> {
    if name == "duration" {
        let number = match value {
            Value::Null => return Ok(Json::Null),
            Value::Int(_) | Value::Float(_) => to_json(value),
            Value::String(text) => number(text.trim()),
            _ => Json::Null,
        };
        return if number.is_number() {
            Ok(number)
        } else {
            Err(Failure::text(400, "时长必须是数字，修改没有保存"))
        };
    }
    if matches!(value, Value::Array(_) | Value::Object(_)) {
        let label = match name {
            "title" => "标题",
            "code" => "番号",
            "actress" => "演员",
            _ => "发行日",
        };
        let detail = format!("{label}必须是文字，修改没有保存");
        return Err(Failure::text(400, detail));
    }
    Ok(to_json(value))
}

/// 不是有限的数字时为 `null`。
fn number(text: &str) -> Json {
    match text.parse::<i64>() {
        Ok(integer) => json!(integer),
        Err(_) => json!(text.parse::<f64>().unwrap_or(f64::NAN)),
    }
}

pub async fn movie_edit(
    State(module): Module,
    Path(movie_id): Path<String>,
    body: JsonObject,
) -> Answer {
    let movie_id = path_int("movie_id", &movie_id)?;
    let mut fields = Map::new();
    for name in ["title", "code", "actress", "release_date", "duration"] {
        if let Some(value) = body.get(name) {
            fields.insert(name.to_owned(), edited(name, value)?);
        }
    }
    if fields.is_empty() {
        return Err(Failure::text(400, "No fields to update"));
    }
    let args = json!({ "movie_id": movie_id, "fields": fields });
    module.run(CommandName::CatalogMovieEdit, args).await?;
    done()
}

pub async fn movie_delete(State(module): Module, Path(movie_id): Path<String>) -> Answer {
    let args = json!({ "movie_id": path_int("movie_id", &movie_id)? });
    module.run(CommandName::CatalogMovieDelete, args).await?;
    done()
}

/// 密码原样交给 storaged 哈希：空值删除，类型不对由它拒绝，旧密码不受影响。
pub async fn library_password(State(module): Module, body: JsonObject) -> Answer {
    let media_root = text(&body, "media_root");
    if media_root.is_empty() {
        return Err(Failure::bad_request());
    }
    let password = body.get("password").map_or_else(|| json!(""), to_json);
    let args = json!({ "media_root": media_root, "password": password });
    module
        .run(CommandName::CatalogLibraryPasswordsSet, args)
        .await?;
    done()
}

pub async fn category_create(State(module): Module, body: JsonObject) -> Answer {
    save_category(&module, body.pairs().to_vec()).await
}

pub async fn category_update(
    State(module): Module,
    Path(cat_id): Path<String>,
    body: JsonObject,
) -> Answer {
    let cat_id = path_int("cat_id", &cat_id)?;
    let mut category = body.pairs().to_vec();
    set(&mut category, "id", Value::Int(cat_id));
    save_category(&module, category).await
}

/// `save_category`：`id` 为真值时更新，否则新增；回显请求体，新增时填入新编号。
async fn save_category(module: &Catalog, mut category: Vec<(String, Value)>) -> Answer {
    let field = |name: &str| {
        let found = category.iter().find(|(key, _)| key == name);
        found.map(|(_, value)| value)
    };
    // Python 在缺少名称时抛 KeyError（DIFF-051）。
    let name = field("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Failure::text(400, "name required"))?;
    let movie_ids = field("movie_ids").map_or_else(|| json!([]), to_json);
    let id = field("id").filter(|id| is_truthy(id)).map(to_json);

    let mut args = json!({ "name": name, "movie_ids": movie_ids });
    let creating = id.is_none();
    let command = match id {
        Some(id) => {
            args["id"] = id;
            CommandName::CatalogCategoriesUpdate
        }
        None => CommandName::CatalogCategoriesCreate,
    };
    let saved = module.run(command, args).await?;
    if creating {
        let id = saved["id"].as_i64().ok_or_else(|| {
            tracing::error!("storaged 新增分类后没有返回编号");
            Failure::internal()
        })?;
        set(&mut category, "id", Value::Int(id));
    }
    Ok(web::value(&Value::Object(category)))
}

pub async fn category_delete(State(module): Module, Path(cat_id): Path<String>) -> Answer {
    let args = json!({ "id": path_int("cat_id", &cat_id)? });
    module
        .run(CommandName::CatalogCategoriesDelete, args)
        .await?;
    done()
}

pub async fn tag_add(
    State(module): Module,
    Path(movie_id): Path<String>,
    body: JsonObject,
) -> Answer {
    let movie_id = path_int("movie_id", &movie_id)?;
    let tag = text(&body, "tag");
    if tag.is_empty() {
        return Err(Failure::bad_request());
    }
    let args = json!({ "movie_id": movie_id, "tag": tag });
    let storage = module.platform.storage();
    let name = CommandName::CatalogTagsAdd.as_str();
    let saved = storage.command(name, args).await;
    saved.map_err(|error| {
        if error.code() == ErrorCode::NotFound.as_str() {
            Failure::movie_not_found()
        } else {
            error.into()
        }
    })?;
    done()
}

pub async fn tag_remove(
    State(module): Module,
    Path((movie_id, tag)): Path<(String, String)>,
) -> Answer {
    let args = json!({ "movie_id": path_int("movie_id", &movie_id)?, "tag": tag });
    module.run(CommandName::CatalogTagsRemove, args).await?;
    done()
}

pub async fn review_approve(State(module): Module, Path(movie_id): Path<String>) -> Answer {
    let args = json!({ "movie_id": path_int("movie_id", &movie_id)? });
    module.run(CommandName::CatalogReviewApprove, args).await?;
    done()
}

pub async fn review_clear(State(module): Module) -> Answer {
    module
        .run(CommandName::CatalogReviewClear, json!({}))
        .await?;
    done()
}

/// 目录是每条目录写路由第一个检查的参数。
fn folder(body: &JsonObject) -> Result<String, Failure> {
    let folder = text(body, "folder");
    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    Ok(folder)
}

/// `data.get(key, "")`，假值都算空串。
fn text(body: &JsonObject, key: &str) -> String {
    match body.truthy(key) {
        Some(_) => body.string(key).unwrap_or_default(),
        None => String::new(),
    }
}

/// `dict[key] = value`：已有的键保持原来的位置。
fn set(members: &mut Vec<(String, Value)>, key: &str, value: Value) {
    match members.iter_mut().find(|(name, _)| name == key) {
        Some((_, slot)) => *slot = value,
        None => members.push((key.to_owned(), value)),
    }
}
