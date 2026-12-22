//! 从刮削字典生成候选与 `apply-fields`。

use plugin_support::json::Json;
use plugin_support::types::{ApplyFields, Candidate, Staff};

fn text(value: &Json, key: &str) -> Option<String> {
    value.truthy(key).map(Json::py_str)
}

fn year(row: &Json) -> Option<i32> {
    let date = text(row, "release_date")?;
    let digits: String = date.chars().take(4).collect();
    (digits.len() == 4 && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

pub fn candidate(row: &Json) -> Candidate {
    Candidate {
        source: text(row, "source").unwrap_or_default(),
        source_id: text(row, "source_id").unwrap_or_default(),
        title: text(row, "title").unwrap_or_default(),
        original_title: text(row, "original_title"),
        year: year(row),
        media_type: text(row, "media_type"),
        poster_url: text(row, "poster_url"),
        backdrop_url: text(row, "backdrop_url"),
        overview: text(row, "overview"),
        score: row.get("score").and_then(Json::as_f64),
        raw_json: Some(row.dumps()),
    }
}

/// 去掉没有姓名的条目；演员的 `character` 写进 `role`。
pub fn staff(detail: &Json, key: &str) -> Vec<Staff> {
    let people = detail.get(key).and_then(Json::as_array).unwrap_or_default();
    people
        .iter()
        .map(|person| Staff {
            name: text(person, "name").unwrap_or_default().trim().to_string(),
            role: text(person, "character"),
            job: text(person, "job"),
            department: None,
            person_id: text(person, "id").or_else(|| text(person, "person_id")),
            profile_path: text(person, "profile_path"),
            source: Some("tmdb".to_string()),
        })
        .filter(|person| !person.name.is_empty())
        .collect()
}

/// 详情字典 → `apply-fields`。关键词只留在 `scraper-raw`，与 Python 的实际输出一致。
/// 没有标题的详情视为无结果。
pub fn apply_fields(detail: &Json) -> Option<ApplyFields> {
    let title = text(detail, "title")?;
    let source = text(detail, "source").unwrap_or_default();
    let source_id = text(detail, "source_id");
    let cover = text(detail, "poster_url");
    let backdrop = text(detail, "backdrop_url");
    let is_title = source == "tmdb";
    let genres: Vec<String> = text(detail, "genre")
        .unwrap_or_default()
        .split(',')
        .map(|genre| genre.trim().to_string())
        .filter(|genre| !genre.is_empty())
        .collect();
    let studios = detail.get("studios").and_then(Json::as_array);
    let thumbnail = backdrop.clone().or_else(|| cover.clone());
    Some(ApplyFields {
        title: Some(title),
        original_title: text(detail, "original_title"),
        overview: text(detail, "overview"),
        release_date: text(detail, "release_date"),
        duration: detail.truthy("runtime").and_then(Json::as_i64),
        javdb_score: detail.truthy("score").and_then(Json::as_f64),
        javdb_likes: detail.truthy("votes").and_then(Json::as_i64),
        javdb_thumbnails: thumbnail.map(|url| Json::Array(vec![Json::String(url)]).dumps()),
        cover_remote: cover,
        backdrop_url: backdrop,
        tmdb_id: source_id
            .as_ref()
            .filter(|_| is_title)
            .and_then(|id| id.parse().ok()),
        tmdb_type: text(detail, "media_type").filter(|_| is_title),
        scraper_source: Some(source),
        source_id,
        scraper_raw: Some(detail.dumps()),
        cast: staff(detail, "cast"),
        crew: staff(detail, "crew"),
        genre: Some(genres.join(", ")).filter(|genre| !genre.is_empty()),
        studios: studios
            .unwrap_or_default()
            .iter()
            .filter(|studio| studio.is_truthy())
            .map(Json::py_str)
            .collect(),
        tagline: text(detail, "tagline"),
        status: text(detail, "status"),
        content_rating: text(detail, "content_rating"),
        ..ApplyFields::default()
    })
}
