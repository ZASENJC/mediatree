//! 搜索与详情：把上游响应投影成 Python 写进缓存和 `scraper_raw` 的字典。

use crate::api::{image, objects, Api, Failure, LANGUAGE};
use plugin_support::json::Json;
use plugin_support::types::Host;

const DETAIL_APPEND: &str = "credits,external_ids,keywords,release_dates,content_ratings";
const SEARCH_CAP: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Movie,
    Tv,
    Collection,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Movie => "movie",
            Kind::Tv => "tv",
            Kind::Collection => "collection",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "movie" => Some(Kind::Movie),
            "tv" => Some(Kind::Tv),
            "collection" => Some(Kind::Collection),
            _ => None,
        }
    }
}

/// 失败时返回已得到的结果，不写缓存；空结果写入缓存等于删除该行。
/// 给出 `year` 时只要那一年的，另存一份缓存。
pub fn search<H: Host>(
    api: &mut Api<'_, H>,
    kind: Kind,
    query: &str,
    year: Option<i64>,
) -> Vec<Json> {
    let query = query.trim();
    if !api.has_auth() || query.is_empty() {
        return Vec::new();
    }
    let mut key = format!("tmdb_search:{}:{query}", kind.as_str());
    let year = year.map(|year| year.to_string());
    let mut params = vec![("query", query), ("language", LANGUAGE)];
    if let Some(year) = &year {
        key.push_str(&format!(":year={year}"));
        params.push(match kind {
            Kind::Tv => ("first_air_date_year", year),
            // 任何一个国家在这一年上映都算。
            _ => ("year", year),
        });
    }
    if let Some(Json::Array(rows)) = api.cached(&key) {
        return rows;
    }
    let path = format!("/search/{}", kind.as_str());
    let mut rows = Vec::new();
    let outcome = api.get(&path, &params).and_then(|data| {
        // 指定年份的搜索 Python 没有，不受它的条数限制。
        let cap = year.as_ref().map_or(SEARCH_CAP, |_| usize::MAX);
        for item in objects(&data, "results")?.iter().take(cap) {
            rows.push(match kind {
                Kind::Collection => collection_row(item, query),
                _ => search_row(item, kind, query)?,
            });
        }
        Ok::<(), Failure>(())
    });
    if let Err(failure) = outcome {
        api.fail(&path, failure);
        return rows;
    }
    let rows = Json::Array(rows);
    api.store(&key, &rows);
    match rows {
        Json::Array(rows) => rows,
        _ => Vec::new(),
    }
}

/// `a.get(first) or a.get(second, "")`
fn either_text(item: &Json, first: &str, second: &str) -> Json {
    match item.truthy(first) {
        Some(value) => value.clone(),
        None => item.text_field(second),
    }
}

fn release_date(item: &Json) -> Json {
    match item.truthy("release_date") {
        Some(value) => value.clone(),
        None => item.field("first_air_date"),
    }
}

fn search_row(item: &Json, kind: Kind, query: &str) -> Result<Json, String> {
    let id = item.get("id").ok_or("search result without id")?;
    let title = item
        .truthy("title")
        .or_else(|| item.truthy("name"))
        .cloned()
        .unwrap_or_else(|| Json::str(query));
    Ok(Json::object([
        ("source", Json::str("tmdb")),
        ("source_id", Json::str(id.py_str())),
        ("media_type", Json::str(kind.as_str())),
        ("title", title),
        (
            "original_title",
            either_text(item, "original_title", "original_name"),
        ),
        ("overview", item.text_field("overview")),
        ("poster_url", image(item, "poster_path", "w500")),
        ("backdrop_url", image(item, "backdrop_path", "w1280")),
        ("release_date", release_date(item)),
        ("score", item.field("vote_average")),
        ("votes", item.field("vote_count")),
        (
            "genre_ids",
            item.get("genre_ids")
                .cloned()
                .unwrap_or(Json::Array(vec![])),
        ),
    ]))
}

fn collection_row(item: &Json, query: &str) -> Json {
    let text = |key: &str| item.truthy(key).cloned();
    Json::object([
        ("source", Json::str("tmdb_collection")),
        (
            "source_id",
            Json::str(text("id").map_or(String::new(), |id| id.py_str())),
        ),
        ("media_type", Json::str("collection")),
        (
            "title",
            text("name")
                .or_else(|| text("title"))
                .unwrap_or_else(|| Json::str(query)),
        ),
        (
            "original_title",
            text("original_name").unwrap_or_else(|| Json::str("")),
        ),
        ("overview", item.text_field("overview")),
        ("poster_url", image(item, "poster_path", "w500")),
        ("backdrop_url", image(item, "backdrop_path", "w1280")),
        ("release_date", Json::str("")),
        ("score", Json::Null),
        ("raw", item.clone()),
    ])
}

/// 详情字典；`source_id` 不是数字时上游必然没有，直接返回 `None`。
pub fn fetch<H: Host>(api: &mut Api<'_, H>, kind: Kind, source_id: &str) -> Option<Json> {
    let source_id = source_id.trim();
    if source_id.is_empty() || !source_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let path = format!("/{}/{source_id}", kind.as_str());
    if kind == Kind::Collection {
        let key = format!("tmdb_collection:v1:{source_id}");
        return api.fetch(&key, &path, &[("language", LANGUAGE)], |data| {
            project_collection(source_id, data)
        });
    }
    let key = format!("tmdb_id:v3:{}:{source_id}", kind.as_str());
    let params = [
        ("language", LANGUAGE),
        ("append_to_response", DETAIL_APPEND),
    ];
    api.fetch(&key, &path, &params, |data| {
        project_detail(kind, source_id, data)
    })
}

/// 按 IMDB ID 查找：电影结果优先于剧集。返回的字典带 `media_type` 与 `source_id`。
pub fn fetch_by_imdb<H: Host>(api: &mut Api<'_, H>, imdb_id: &str) -> Option<Json> {
    if !api.has_auth() {
        return None;
    }
    let key = format!("tmdb_imdb:{imdb_id}");
    if let Some(cached) = api.cached(&key) {
        return Some(cached);
    }
    let path = format!("/find/{imdb_id}");
    let params = [("external_source", "imdb_id"), ("language", LANGUAGE)];
    let first = api.get(&path, &params).and_then(|data| {
        for (kind, list) in [(Kind::Movie, "movie_results"), (Kind::Tv, "tv_results")] {
            if let Some(item) = objects(&data, list)?.first() {
                let id = item.get("id").ok_or("find result without id".to_string())?;
                return Ok(Some((kind, id.py_str())));
            }
        }
        Ok(None)
    });
    let detail = match first {
        Ok(found) => found.and_then(|(kind, id)| fetch(api, kind, &id)),
        Err(failure) => {
            api.fail(&path, failure);
            return None;
        }
    };
    let detail = detail.filter(|detail| detail.truthy("title").is_some());
    if detail.is_some() || !api.failures.any() {
        api.store(&key, detail.as_ref().unwrap_or(&Json::Null));
    }
    detail
}

fn credits(data: &Json, section: &str, label: &str) -> Result<Json, String> {
    let credits = data.truthy("credits").cloned().unwrap_or(Json::Null);
    Ok(Json::Array(
        objects(&credits, section)?
            .iter()
            .map(|person| credit(person, label))
            .collect(),
    ))
}

/// 演职员条目；`label` 对演员是 `character`，对职员是 `job`。
pub fn credit(person: &Json, label: &str) -> Json {
    let person_id = person.get("id").map_or(String::new(), Json::py_str);
    Json::object([
        ("name", person.text_field("name")),
        (label, person.text_field(label)),
        ("id", person.field("id")),
        ("person_id", Json::str(person_id)),
        ("profile_path", image(person, "profile_path", "w185")),
    ])
}

fn names(items: &[Json]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| item.non_empty_str("name"))
        .map(str::to_string)
        .collect()
}

fn genre_names(data: &Json) -> Result<Json, String> {
    let genres = objects(data, "genres")?;
    let names: Option<Vec<&str>> = genres
        .iter()
        .map(|genre| genre.get("name").and_then(Json::as_str))
        .collect();
    let names = names.ok_or("genre without name")?;
    Ok(if names.is_empty() {
        Json::Null
    } else {
        Json::str(names.join(", "))
    })
}

fn keyword_names(data: &Json) -> Result<Json, String> {
    let keywords = data.truthy("keywords").cloned().unwrap_or(Json::Null);
    let list = if keywords.truthy("keywords").is_some() {
        objects(&keywords, "keywords")?
    } else if keywords.truthy("results").is_some() {
        objects(&keywords, "results")?
    } else {
        return Ok(Json::Null);
    };
    Ok(Json::str(names(list).join(", ")))
}

fn runtime(data: &Json) -> Json {
    data.truthy("runtime")
        .or_else(|| data.get("episode_run_time")?.as_array()?.first())
        .cloned()
        .unwrap_or(Json::Int(0))
}

/// 只认美国分级：电影取第一个非空的 `certification`，剧集取 `rating`。
fn content_rating(kind: Kind, data: &Json) -> Result<Json, String> {
    let section = if kind == Kind::Movie {
        "release_dates"
    } else {
        "content_ratings"
    };
    let ratings = data.truthy(section).cloned().unwrap_or(Json::Null);
    let us = objects(&ratings, "results")?
        .iter()
        .find(|entry| entry.get("iso_3166_1").and_then(Json::as_str) == Some("US"));
    let rating = match (us, kind) {
        (None, _) => None,
        (Some(us), Kind::Movie) => objects(us, "release_dates")?
            .iter()
            .find_map(|release| release.truthy("certification").cloned()),
        (Some(us), _) => us.truthy("rating").cloned(),
    };
    Ok(rating.unwrap_or_else(|| Json::str("")))
}

fn seasons(data: &Json) -> Result<Json, String> {
    let zero = |item: &Json, key: &str| item.get(key).cloned().unwrap_or(Json::Int(0));
    Ok(Json::Array(
        objects(data, "seasons")?
            .iter()
            .map(|season| {
                Json::object([
                    ("season_number", season.field("season_number")),
                    ("name", season.text_field("name")),
                    ("episode_count", zero(season, "episode_count")),
                    ("poster_path", image(season, "poster_path", "w500")),
                    ("overview", season.text_field("overview")),
                ])
            })
            .collect(),
    ))
}

fn project_detail(kind: Kind, source_id: &str, data: Json) -> Result<Json, String> {
    let studios = names(objects(&data, "production_companies")?);
    let external = data.truthy("external_ids").cloned().unwrap_or(Json::Null);
    let zero = |key: &str| data.get(key).cloned().unwrap_or(Json::Int(0));
    Ok(Json::object([
        ("source", Json::str("tmdb")),
        ("source_id", Json::str(source_id)),
        ("media_type", Json::str(kind.as_str())),
        ("title", either_text(&data, "title", "name")),
        (
            "original_title",
            either_text(&data, "original_title", "original_name"),
        ),
        ("overview", data.text_field("overview")),
        ("poster_url", image(&data, "poster_path", "w500")),
        ("backdrop_url", image(&data, "backdrop_path", "w1280")),
        ("release_date", release_date(&data)),
        ("score", data.field("vote_average")),
        ("votes", data.field("vote_count")),
        ("runtime", runtime(&data)),
        ("genre", genre_names(&data)?),
        ("keywords", keyword_names(&data)?),
        ("tagline", data.field("tagline")),
        ("status", data.field("status")),
        ("content_rating", content_rating(kind, &data)?),
        ("cast", credits(&data, "cast", "character")?),
        ("crew", credits(&data, "crew", "job")?),
        (
            "studios",
            Json::Array(studios.into_iter().map(Json::String).collect()),
        ),
        ("imdb_id", external.field("imdb_id")),
        ("seasons", seasons(&data)?),
        ("number_of_seasons", zero("number_of_seasons")),
        ("number_of_episodes", zero("number_of_episodes")),
        ("raw", data),
    ]))
}

/// 合集发行日期取各部影片中最早的一个。
fn project_collection(source_id: &str, data: Json) -> Result<Json, String> {
    let upstream_parts = match data.get("parts") {
        Some(Json::Array(parts)) => parts.as_slice(),
        _ => &[],
    };
    let mut parts = Vec::new();
    for part in upstream_parts {
        let Json::Object(pairs) = part else { continue };
        let mut pairs = pairs.clone();
        for (key, source, size) in [
            ("poster_url", "poster_path", "w500"),
            ("backdrop_url", "backdrop_path", "w1280"),
        ] {
            let url = image(part, source, size);
            if url != Json::Null {
                pairs.push((key.to_string(), url));
            }
        }
        parts.push(Json::Object(pairs));
    }
    let earliest = parts
        .iter()
        .filter_map(|part| part.truthy("release_date"))
        .map(Json::py_str)
        .min()
        .unwrap_or_default();
    let original = data.truthy("original_name").cloned();
    let title = data
        .truthy("name")
        .or_else(|| data.truthy("title"))
        .cloned();
    Ok(Json::object([
        ("source", Json::str("tmdb_collection")),
        ("source_id", Json::str(source_id)),
        ("media_type", Json::str("collection")),
        ("title", title.unwrap_or_else(|| Json::str(""))),
        ("original_title", original.unwrap_or_else(|| Json::str(""))),
        ("overview", data.text_field("overview")),
        ("poster_url", image(&data, "poster_path", "w500")),
        ("backdrop_url", image(&data, "backdrop_path", "w1280")),
        ("release_date", Json::str(earliest)),
        ("parts", Json::Array(parts)),
        ("raw", data),
    ]))
}
