//! 读路由。参数按 Python 函数签名的顺序读取，422 才会按同样的顺序列出错误。

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use mt_store::pyjson::Value;
use mt_store::queries::library::stored_library_scrapers;
use mt_store::queries::{
    get_all_library_settings, get_categories, get_folder_specials, get_library_password_hash,
    get_library_passwords, get_library_settings, get_media_roots, get_movie_detail, get_movies,
    get_review_queue, has_any_library_setting, FolderNode, MoviePage, MovieQuery, QueryError,
    ScraperAvailability,
};
use mt_store::row::Row;
use mt_store::ReadOnlyStore;
use sdk::web::{self, is_truthy, path_int, Failure, JsonObject, Params};
use sdk::CommandName;
use serde_json::json;

use crate::tree::{display_name, folder_tree};
use crate::Catalog;

pub type Module = State<Arc<Catalog>>;
pub type Answer = Result<Response, Failure>;

pub async fn setup_status(State(module): Module) -> Answer {
    let configured = module
        .database
        .read(|store| has_any_library_setting(store.connection()))
        .await?;
    let roots = module.libraries().await.roots().to_vec();
    Ok(web::json(
        &json!({ "needs_setup": !configured, "roots": roots }),
    ))
}

/// 保存的刮削器不可用时，`scraper` 是实际使用的，`scraper_fallback_from` 是原来保存的（DIFF-064）。
pub async fn library_settings(State(module): Module) -> Answer {
    let builtin = module.builtin_scrapers();
    let (mut rows, stored) = module
        .database
        .read(move |store| {
            let conn = store.connection();
            let scrapers = ScraperAvailability::load(conn, builtin)?;
            let rows = get_all_library_settings(conn, &scrapers)?;
            Ok((rows, stored_library_scrapers(conn)?))
        })
        .await?;
    for row in &mut rows {
        let same_root = |(root, _): &&(String, _)| row.text("media_root") == Some(root);
        let original = stored
            .iter()
            .find(same_root)
            .and_then(|(_, name)| Some(name.as_ref()?.trim().to_lowercase()))
            // `tmdb` 是 `tmdb_movie` 的旧名，不算回退。
            .filter(|name| !name.is_empty() && name != "tmdb");
        if let Some(original) = original.filter(|name| row.text("scraper") != Some(name)) {
            row.set("scraper_fallback_from", Value::String(original));
        }
    }
    Ok(web::value(&array(&rows)))
}

pub async fn folders(State(module): Module, params: Params) -> Answer {
    let media_root = params.string("media_root", "");
    let roots = module.libraries().await.roots().to_vec();
    let nodes = module
        .database
        .read(move |store| folder_tree(store, &media_root, &roots))
        .await?;
    let tree = Value::Array(nodes.iter().map(FolderNode::to_value).collect());
    Ok(web::value(&Value::object([("tree", tree)])))
}

pub async fn movies(State(module): Module, mut params: Params) -> Answer {
    let query = MovieQuery {
        folder: params.string("folder", ""),
        loose_in: None,
        tag: params.string("tag", ""),
        code: params.string("code", ""),
        actress: params.string("actress", ""),
        staff: params.string("staff", ""),
        category_id: params.int("category_id", 0),
        media_root: params.string("media_root", ""),
        sort: params.string("sort", "created_desc"),
        limit: params.int("limit", 50),
        offset: params.int("offset", 0),
    };
    list(&module, params.finish(query)?).await
}

fn has_members(store: &ReadOnlyStore, category: i64) -> Result<bool, QueryError> {
    let categories = get_categories(store.connection())?;
    let found = categories
        .iter()
        .find(|row| row.integer("id") == Some(category));
    Ok(found.is_some_and(|row| row.get("movie_ids").is_some_and(is_truthy)))
}

pub async fn favorites(State(module): Module, mut params: Params) -> Answer {
    let query = MovieQuery {
        tag: "favorite".to_owned(),
        media_root: params.string("media_root", ""),
        sort: params.string("sort", "created_desc"),
        limit: params.int("limit", 50),
        offset: params.int("offset", 0),
        ..MovieQuery::default()
    };
    list(&module, params.finish(query)?).await
}

/// 直接放在媒体库根目录的影片。目录树把它们归在名叫 `.` 的节点里（DIFF-122）。
pub async fn loose_movies(State(module): Module, mut params: Params) -> Answer {
    let media_root = params.string("media_root", "");
    // 不指定库时与目录树一样，只列当前的媒体库。
    let libraries = if media_root.is_empty() {
        module.libraries().await.roots().to_vec()
    } else {
        Vec::new()
    };
    let query = MovieQuery {
        loose_in: Some(libraries),
        media_root,
        sort: params.string("sort", "created_desc"),
        limit: params.int("limit", 50),
        offset: params.int("offset", 0),
        ..MovieQuery::default()
    };
    list(&module, params.finish(query)?).await
}

async fn list(module: &Catalog, query: MovieQuery) -> Answer {
    let page = module
        .database
        .read(move |store| {
            let category = query.category_id;
            // 查询函数照 Python 在这种情况下返回全部影片（DIFF-025）。
            if category != 0 && !has_members(store, category)? {
                return Ok(MoviePage {
                    movies: Vec::new(),
                    total: 0,
                });
            }
            get_movies(store.connection(), &query)
        })
        .await?;
    Ok(web::value(&page.to_value()))
}

pub async fn detail(State(module): Module, Path(movie_id): Path<String>) -> Answer {
    let movie_id = path_int("movie_id", &movie_id)?;
    let movie = module
        .database
        .read(move |store| get_movie_detail(store.connection(), movie_id))
        .await?
        .ok_or_else(Failure::movie_not_found)?;
    Ok(web::value(&movie.to_value()))
}

pub async fn folder_specials(State(module): Module, mut params: Params) -> Answer {
    let folder = params.string("folder", "");
    let media_root = params.string("media_root", "");
    let include_movies = params.bool("include_movies", false);
    params.finish(())?;
    if folder.is_empty() {
        return Err(Failure::text(400, "folder required"));
    }
    let media_root = module.enabled_library(&media_root).await?;
    specials(&module, folder, media_root, include_movies).await
}

/// 保存特殊集开关的写路由也用它回答。
pub async fn specials(
    module: &Catalog,
    folder: String,
    media_root: String,
    include_movies: bool,
) -> Answer {
    let specials = module
        .database
        .read(move |store| {
            get_folder_specials(store.connection(), &folder, &media_root, include_movies)
        })
        .await?;
    Ok(web::value(&specials.to_value()))
}

pub async fn media_roots(State(module): Module) -> Answer {
    let builtin = module.builtin_scrapers();
    let libraries = module.libraries().await;
    let (stats, passwords, settings) = module
        .database
        .read(move |store| {
            let conn = store.connection();
            let scrapers = ScraperAvailability::load(conn, builtin)?;
            Ok((
                get_media_roots(conn)?,
                get_library_passwords(conn)?,
                get_all_library_settings(conn, &scrapers)?,
            ))
        })
        .await?;
    let mut items: Vec<_> = libraries
        .roots()
        .iter()
        .map(|root| {
            let count = stats.iter().find(|stat| stat.path == *root);
            let settings = settings
                .iter()
                .find(|row| row.text("media_root") == Some(root));
            let text = |key| settings.and_then(|row| row.text(key));
            let hashed = text("password_hash").is_some_and(|hash| !hash.is_empty());
            json!({
                "path": root,
                "label": display_name(root),
                "movie_count": count.map_or(0, |stat| stat.movie_count),
                "locked": hashed || passwords.contains(root),
                "scraper": text("scraper").unwrap_or("auto"),
            })
        })
        .collect();
    if items.is_empty() {
        items.push(json!({
            "path": libraries.base(),
            "label": "media",
            "movie_count": 0,
            "locked": false,
            "scraper": "auto",
        }));
    }
    Ok(web::json(&json!({ "items": items })))
}

pub async fn library_passwords(State(module): Module) -> Answer {
    let roots = module
        .database
        .read(|store| get_library_passwords(store.connection()))
        .await?;
    let items: Vec<_> = roots
        .iter()
        .map(|root| json!({ "media_root": root }))
        .collect();
    Ok(web::json(&items))
}

/// 结果只供界面提示，服务端不据此限制访问（DIFF-011）。没有设密码的库接受任何输入。
pub async fn library_verify(State(module): Module, body: JsonObject) -> Answer {
    let media_root = body.string("media_root").unwrap_or_default();
    if media_root.is_empty() {
        return Err(Failure::bad_request());
    }
    let password = body.exact_string("password").unwrap_or("").to_owned();
    let root = media_root.clone();
    let stored = module
        .database
        .read(move |store| {
            let conn = store.connection();
            let filled = |hash: &String| !hash.is_empty();
            if let Some(hash) = get_library_password_hash(conn, &root)?.filter(filled) {
                return Ok(Some(hash));
            }
            let settings = get_library_settings(conn, &root, &ScraperAvailability::default())?;
            let hash = settings.and_then(|row| row.text("password_hash").map(str::to_owned));
            Ok(hash.filter(filled))
        })
        .await?;
    let Some(stored) = stored else {
        return Ok(web::json(&json!({ "ok": true })));
    };
    let (stored, check) = web::blocking(move || {
        let check = mt_auth::verify_password(&password, &stored);
        (stored, check)
    })
    .await;
    if let Some(upgraded) = check.upgraded {
        let args = json!({
            "media_root": media_root, "previous_hash": stored, "password_hash": upgraded,
        });
        let name = CommandName::CatalogLibraryPasswordsUpgrade.as_str();
        // 密码已经核对完，换不成新格式不影响这次结果，下次验证会再试。
        if let Err(error) = module.platform.storage().command(name, args).await {
            tracing::warn!(media_root, %error, "没能把库密码换成新的哈希格式");
        }
    }
    Ok(web::json(&json!({ "ok": check.valid })))
}

pub async fn categories(State(module): Module) -> Answer {
    let rows = module
        .database
        .read(|store| get_categories(store.connection()))
        .await?;
    Ok(web::value(&array(&rows)))
}

pub async fn review_queue(State(module): Module, mut params: Params) -> Answer {
    let limit = params.int("limit", 50);
    let offset = params.int("offset", 0);
    params.finish(())?;
    let queue = module
        .database
        .read(move |store| get_review_queue(store.connection(), limit, offset))
        .await?;
    Ok(web::value(&queue.to_value()))
}

fn array(rows: &[Row]) -> Value {
    Value::Array(rows.iter().map(Row::to_value).collect())
}
