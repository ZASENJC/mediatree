//! 影片字典 → 候选与 `apply-fields`。

use plugin_support::json::{parse, Json};
use plugin_support::types::{ApplyFields, Candidate, Staff};

const SOURCE: &str = "javdatabase";

fn text(row: &Json, key: &str) -> Option<String> {
    row.truthy(key).map(Json::py_str)
}

fn person(name: &str, job: Option<&str>) -> Staff {
    Staff {
        name: name.to_string(),
        job: job.map(str::to_string),
        source: Some(SOURCE.to_string()),
        ..Staff::default()
    }
}

fn split(list: &str, separators: &[char]) -> Vec<String> {
    list.split(separators)
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

/// 没有预览图时用封面顶替。
fn thumbnails(row: &Json) -> Option<String> {
    match row.truthy("javdb_thumbnails") {
        Some(Json::String(list)) => Some(list.clone()),
        Some(list) => Some(list.dumps()),
        None => text(row, "cover_remote").map(|url| Json::Array(vec![Json::String(url)]).dumps()),
    }
}

fn overview(row: &Json) -> Option<String> {
    text(row, "overview").or_else(|| match row.truthy("javdb_comments")? {
        Json::String(comment) => Some(comment.clone()),
        Json::Array(comments) => comments
            .iter()
            .find(|comment| comment.is_truthy())
            .map(Json::py_str),
        _ => None,
    })
}

/// 没有标题的页面视为无结果。
pub fn apply_fields(row: &Json) -> Option<ApplyFields> {
    let title = text(row, "title")?;
    let source_id = text(row, "dvd_id").or_else(|| text(row, "source_id"));
    let actress = text(row, "actress");
    let studio = text(row, "studio");
    let director = text(row, "director");
    let crew = [(&director, "Director"), (&studio, "Studio")];
    let genres = split(&text(row, "genre").unwrap_or_default(), &[',']);
    Some(ApplyFields {
        original_title: text(row, "original_title").or_else(|| Some(title.clone())),
        title: Some(title),
        overview: overview(row),
        release_date: text(row, "release_date"),
        duration: row.truthy("duration").and_then(Json::as_i64),
        javdb_url: text(row, "javdb_url"),
        javdb_score: row.truthy("javdb_score").and_then(Json::as_f64),
        javdb_likes: row.truthy("javdb_likes").and_then(Json::as_i64),
        javdb_thumbnails: thumbnails(row),
        cover_remote: text(row, "cover_remote"),
        scraper_source: Some(SOURCE.to_string()),
        javdb_id: source_id.clone(),
        source_id,
        scraper_raw: Some(row.dumps()),
        cast: split(actress.as_deref().unwrap_or(""), &[',', '，', '、', '/'])
            .iter()
            .map(|name| person(name, None))
            .collect(),
        actress,
        crew: crew
            .iter()
            .filter_map(|(name, job)| Some(person(name.as_deref()?, Some(job))))
            .collect(),
        genre: (!genres.is_empty()).then(|| genres.join(", ")),
        studios: studio.into_iter().collect(),
        ..ApplyFields::default()
    })
}

pub fn candidate(row: &Json) -> Option<Candidate> {
    let fields = apply_fields(row)?;
    let year = fields
        .release_date
        .as_deref()
        .and_then(|date| date.get(..4));
    Some(Candidate {
        source: SOURCE.to_string(),
        source_id: fields.source_id.unwrap_or_default(),
        title: fields.title.unwrap_or_default(),
        original_title: fields.original_title,
        year: year.and_then(|year| year.parse().ok()),
        media_type: Some("movie".to_string()),
        poster_url: fields.cover_remote,
        backdrop_url: None,
        overview: fields.overview,
        score: None,
        raw_json: fields.scraper_raw,
    })
}

/// 扫描时明确判定“文件名里没有番号”的影片不查询。
pub fn code_is_not_explicit(movie_json: Option<&str>) -> bool {
    let movie = movie_json.and_then(|text| parse(text).ok());
    let metadata = match movie.as_ref().and_then(|movie| movie.get("local_metadata")) {
        Some(Json::String(text)) => parse(text).unwrap_or(Json::Null),
        Some(other) => other.clone(),
        None => Json::Null,
    };
    metadata.get("jav_code_explicit") == Some(&Json::Bool(false))
}
