//! 手动匹配时的查询：候选条目、候选的背景图、可以换的封面。都不写库。

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use contracts::error::ValidationError;
use futures_util::future::join_all;
use futures_util::{stream, FutureExt as _, StreamExt as _};
use mt_store::pyjson::Value as PyValue;
use mt_store::queries::metadata::movie_artwork;
use sdk::web::{self, Failure, JsonObject, Params};
use serde_json::{json, Value};

use crate::manual::{check_javdatabase, entry_of, refused, text_of};
use crate::module::Metadata;
use crate::plugin::Context;
use crate::scrapers::{Scrapers, COLLECTION, JAVDATABASE};

/// 没有指定来源时依次列出它们的结果。
const EVERY_SOURCE: [(&str, Option<&str>); 5] = [
    ("tmdb_movie", Some("movie")),
    ("tmdb_tv", Some("tv")),
    (COLLECTION, Some("collection")),
    ("bangumi", None),
    (JAVDATABASE, Some("movie")),
];
const PARALLEL_DETAILS: usize = 4;
const MAX_BACKDROPS: usize = 5;

/// 插件给出的候选条目转成 Python 的键名。
fn candidate(wire: &Value, scraper: &str) -> Value {
    let get = |key: &str| wire.get(key).cloned().unwrap_or_default();
    let text = |key: &str| Some(get(key)).filter(|v| !v.is_null()).unwrap_or(json!(""));
    let year = wire["year"].as_i64().filter(|year| *year != 0);
    json!({
        "source": get("source"),
        "source_id": get("source-id"),
        "media_type": text("media-type"),
        "title": get("title"),
        "original_title": text("original-title"),
        "year": year.map(|year| year.to_string()).unwrap_or_default(),
        "poster_url": get("poster-url"),
        "backdrop_url": get("backdrop-url"),
        "overview": text("overview"),
        "score": get("score"),
        "scraper": scraper,
    })
}

fn member<'a>(value: &'a PyValue, key: &str) -> Option<&'a PyValue> {
    match value {
        PyValue::Object(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, v)| v),
        _ => None,
    }
}

fn list<'a>(value: &'a PyValue, key: &str) -> &'a [PyValue] {
    match member(value, key) {
        Some(PyValue::Array(items)) => items,
        _ => &[],
    }
}

/// 可以换的封面：海报按语言和票数排，然后是几张背景图。
fn covers(images: &PyValue) -> Vec<PyValue> {
    let pick = |image: &PyValue, source: &str, keys: &[&str]| {
        let get = |key: &str| member(image, key).cloned().unwrap_or(PyValue::Null);
        let mut picked = vec![("url", get("url")), ("source", PyValue::from(source))];
        picked.extend(keys.iter().map(|key| (*key, get(key))));
        PyValue::object(picked)
    };
    let mut posters: Vec<_> = list(images, "posters").iter().collect();
    posters.sort_by_key(|poster| {
        let language = member(poster, "language").and_then(PyValue::as_str);
        let languages = ["zh", "en", "ja", "ko"];
        let rank = languages.iter().position(|known| Some(*known) == language);
        let votes = member(poster, "vote_count").and_then(PyValue::as_i64);
        (rank.unwrap_or(languages.len()), Reverse(votes.unwrap_or(0)))
    });
    let poster = ["width", "height", "language", "vote_count"];
    let posters = posters
        .iter()
        .map(|image| pick(image, "tmdb_poster", &poster));
    let backdrops = list(images, "backdrops").iter().take(MAX_BACKDROPS);
    let backdrops = backdrops.map(|image| pick(image, "tmdb_backdrop", &["width", "height"]));
    posters.chain(backdrops).collect()
}

/// 响应里的 `errors`：哪些来源出错、为什么。同一个原因只说一次，没有出错时不出现（DIFF-065）。
fn errors_of(failed: impl IntoIterator<Item = Failed>) -> Option<PyValue> {
    let failed: BTreeSet<Failed> = failed.into_iter().collect();
    let errors = failed.into_iter().map(|(scraper, detail)| {
        let pairs = [("scraper", scraper), ("detail", detail)];
        PyValue::object(pairs.map(|(key, text)| (key, PyValue::from(text))))
    });
    let errors: Vec<_> = errors.collect();
    Some(PyValue::Array(errors)).filter(web::is_truthy)
}

/// 出错的来源和给用户看的原因。
type Failed = (String, String);

impl Metadata {
    /// 一个来源的候选条目。
    async fn candidates(
        &self,
        scrapers: &Scrapers,
        (scraper, media_type): (&str, Option<&str>),
        query: &str,
        library: &str,
    ) -> Result<Vec<Value>, Failed> {
        if !scrapers.has_builtin(scraper) && !scrapers.has_plugin(scraper) {
            return Ok(Vec::new());
        }
        let context = Context {
            scraper,
            library,
            bypass_cache: false,
        };
        let found = self.plugins.search(context, query, media_type).await;
        let found = found.map_err(|error| (scraper.to_owned(), error.to_string()))?;
        Ok(found.iter().map(|item| candidate(item, scraper)).collect())
    }

    /// 候选条目的背景图。`Null` 表示没有取到条目。
    async fn backdrop(
        &self,
        scrapers: &Scrapers,
        source: &str,
        source_id: &str,
        media_type: &str,
    ) -> Result<PyValue, Failed> {
        let entry = match source {
            "tmdb_movie" | "tmdb_tv" | JAVDATABASE => None,
            _ => entry_of(scrapers, source, media_type),
        };
        let Some((scraper, media_type)) = entry else {
            return Ok(PyValue::Null);
        };
        let context = Context {
            scraper: &scraper,
            library: "",
            bypass_cache: false,
        };
        let detail = self
            .plugins
            .detail(context, source_id, media_type.as_deref());
        match detail.await {
            Ok(Some(scraped)) => Ok(PyValue::from(scraped.text("backdrop_url"))),
            Ok(None) => Ok(PyValue::Null),
            Err(error) => Err((scraper, error.to_string())),
        }
    }
}

pub async fn search_scrape(
    State(module): State<Arc<Metadata>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let query = text_of(&body, "query", "")?;
    let chosen = text_of(&body, "scraper", "tmdb_movie")?;
    let requested = text_of(&body, "media_root", "")?;
    if query.is_empty() {
        return Err(refused("query required"));
    }
    let (library, (scrapers, settings)) = if requested.is_empty() {
        (String::new(), module.library("").await?)
    } else {
        let (library, scrapers, settings) = module.enabled_library(&requested).await?;
        (library, (scrapers, settings))
    };
    let scraper = scrapers.normalize(Some(&chosen));
    let mut sources = EVERY_SOURCE.to_vec();
    if scraper == "auto" {
        sources.retain(|(name, _)| *name != JAVDATABASE || settings.allows_javdatabase());
    } else {
        check_javdatabase(&scraper, &settings)?;
        sources.retain(|(name, _)| *name == scraper);
        if scrapers.has_plugin(&scraper) {
            sources.push((&scraper, None));
        }
    }
    let searches = sources
        .into_iter()
        .map(|source| module.candidates(&scrapers, source, &query, &library));
    let mut results = Vec::new();
    let mut failed = Vec::new();
    for found in join_all(searches).await {
        match found {
            Ok(found) => results.extend(found),
            Err(error) => failed.push(error),
        }
    }
    let mut answer = json!({ "results": results });
    if let Some(errors) = errors_of(failed) {
        answer["errors"] = web::to_json(&errors);
    }
    Ok(web::json(&answer))
}

pub async fn search_backdrops(
    State(module): State<Arc<Metadata>>,
    body: JsonObject,
) -> Result<Response, Failure> {
    let results = match body.truthy("results") {
        None => &[],
        Some(PyValue::Array(results)) => results.as_slice(),
        Some(_) => return Err(Failure::internal()),
    };
    let (scrapers, _) = module.library("").await?;
    let mut seen = BTreeSet::new();
    let mut lookups = Vec::new();
    for item in results {
        if !matches!(item, PyValue::Object(_)) {
            return Err(Failure::internal());
        }
        let get = |key: &str, default: &str| {
            let value = member(item, key).cloned();
            value.unwrap_or_else(|| PyValue::from(default))
        };
        let source_id = get("source_id", "");
        let (source, media_type) = (get("source", ""), get("media_type", "movie"));
        let key = [&source, &media_type, &source_id].map(plain);
        if !web::is_truthy(&source_id) || !seen.insert(key.clone()) {
            continue;
        }
        let poster = member(item, "poster_url").cloned().unwrap_or(PyValue::Null);
        let (module, scrapers) = (&module, &scrapers);
        let lookup = async move {
            let [name, kind, id] = &key;
            let backdrop = module.backdrop(scrapers, name, id, kind).await;
            let (backdrop, failed) = match backdrop {
                Ok(backdrop) => (backdrop, None),
                Err(failed) => (PyValue::Null, Some(failed)),
            };
            let found = PyValue::object([
                ("source_id", source_id),
                ("source", source),
                ("media_type", media_type),
                ("backdrop_url", backdrop),
                ("poster_url", poster),
            ]);
            (found, failed)
        };
        lookups.push(lookup.boxed());
    }
    let lookups = stream::iter(lookups).buffered(PARALLEL_DETAILS);
    let (backdrops, failed): (Vec<_>, Vec<_>) = lookups.unzip().await;
    let mut answer = vec![("backdrops", PyValue::Array(backdrops))];
    let errors = errors_of(failed.into_iter().flatten());
    answer.extend(errors.map(|errors| ("errors", errors)));
    Ok(web::value(&PyValue::object(answer)))
}

/// 编号可能是数字，也可能是文本。
fn plain(value: &PyValue) -> String {
    match value {
        PyValue::String(text) => text.clone(),
        PyValue::Null => String::new(),
        other => web::value_string(other),
    }
}

pub async fn alternative_covers(
    State(module): State<Arc<Metadata>>,
    Path(id): Path<String>,
) -> Result<Response, Failure> {
    let id = web::path_int("movie_id", &id)?;
    let read = module
        .database
        .read(move |store| movie_artwork(store.connection(), id));
    let Some(movie) = read.await? else {
        return Err(Failure::text(404, "Not Found"));
    };
    let mut found = Vec::new();
    let tmdb_id = movie.integer("tmdb_id").filter(|id| *id != 0);
    let media_type = movie.text("tmdb_type").filter(|name| !name.is_empty());
    if let (Some(tmdb_id), Some(media_type)) = (tmdb_id, media_type) {
        let context = Context {
            scraper: "tmdb_movie",
            library: "",
            bypass_cache: false,
        };
        let args = json!({ "tmdb_id": tmdb_id, "media_type": media_type });
        let images = module.plugins.extras(context, "images", args).await;
        found.extend(images.ok().flatten().iter().flat_map(covers));
    }
    if let Some(current) = movie.text("cover_remote").filter(|url| !url.is_empty()) {
        let (url, source) = (PyValue::from(current), PyValue::from("current"));
        found.push(PyValue::object([("url", url), ("source", source)]));
    }
    let covers = PyValue::Array(found);
    Ok(web::value(&PyValue::object([("covers", covers)])))
}

pub async fn javdb_fetch(
    State(module): State<Arc<Metadata>>,
    params: Params,
) -> Result<Response, Failure> {
    let Some(code) = params.raw("code") else {
        return Err(Failure::validation(vec![ValidationError {
            kind: "missing".to_owned(),
            loc: vec!["query".to_owned(), "code".to_owned()],
            msg: "Field required".to_owned(),
            input: Value::Null,
        }]));
    };
    let requested = params.string("media_root", "");
    let (library, _, settings) = module.enabled_library(&requested).await?;
    check_javdatabase(JAVDATABASE, &settings)?;
    let context = Context {
        scraper: JAVDATABASE,
        library: &library,
        bypass_cache: false,
    };
    let answer = match module.plugins.detail(context, code, Some("movie")).await {
        Ok(found) => {
            let raw = found.map(|scraped| scraped.raw());
            let raw = raw.filter(|raw| !raw.is_empty()).map(Value::Object);
            raw.unwrap_or_else(|| json!({ "error": "Not found" }))
        }
        Err(error) => json!({ "error": error.to_string() }),
    };
    Ok(web::json(&answer))
}
