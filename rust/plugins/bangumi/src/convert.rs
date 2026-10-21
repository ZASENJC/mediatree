//! `apply-fields` - the WIT record that is the plugin/metadata boundary
//! (`03-contracts.md` §8).
//!
//! # Where the values come from
//!
//! The frozen Python produces the legacy dict in
//! `backend/app/scrapers/utils.py:scrape_result_to_legacy` (`utils.py:53-113`) and
//! `scanner._apply_scraped_data` reads it. `specs/bangumi-javdb.md` §7.2 defines
//! the projection onto the 31 WIT names with exactly three transformations:
//!
//! 1. snake_case → kebab-case for the staff record only,
//! 2. `studios` becomes a `list` (the legacy dict stores `", ".join(...)`),
//! 3. `""` / missing → `null`; the three list fields keep `[]`.
//!
//! # The two counter-intuitive mappings (do not "fix" them)
//!
//! * `javdb-score` is the **Bangumi score** (8.3 for subject 8) and
//!   `javdb-likes` is the **Bangumi collection count** (18960). `utils.py:81-82`
//!   reads `raw['score']` / `raw['votes'] or raw['collection_total']`; the field
//!   names are historical baggage from D-01.
//! * `javdb-url` is `https://bgm.tv/subject/{id}` on the detail path and the
//!   upstream `http://bgm.tv/subject/{id}` on the search path - `utils.py:80`
//!   reads `raw.get("javdb_url") or raw.get("bgm_url")`, so both arrive in the same
//!   slot with a different scheme.
//!
//! # `studios` is always empty
//!
//! D-02: `动画制作` goes to **crew** with `job = "Studio"`; Bangumi's ScrapeResult
//! never sets `studios` (`bangumi_scraper.py:211-234` lists every field it sets and
//! `studios` is not among them). Filling `studios` here would change what the
//! library page shows, so [`apply_fields_from_detail`] hard-codes an empty list and
//! a test asserts it.

use crate::api::{DetailRow, SearchRow, Staff};
use crate::naming::clean_folder_name;
use crate::pyjson::{py_json_dumps, Json};

/// The 31 `apply-fields` names, in the WIT order
/// (`03-contracts.md` §8; identical to `APPLY_FIELDS` in the golden generator).
pub const APPLY_FIELD_NAMES: [&str; 31] = [
    "title",
    "original-title",
    "overview",
    "actress",
    "release-date",
    "duration",
    "javdb-url",
    "javdb-score",
    "javdb-likes",
    "javdb-thumbnails",
    "cover-remote",
    "backdrop-url",
    "tmdb-id",
    "tmdb-type",
    "tmdb-season",
    "tmdb-episode",
    "episode-title",
    "episode-still",
    "scraper-source",
    "source-id",
    "bangumi-id",
    "javdb-id",
    "scraper-raw",
    "cast",
    "crew",
    "genre",
    "keywords",
    "studios",
    "tagline",
    "status",
    "content-rating",
];

/// One `apply-fields` record.
///
/// `Option` mirrors WIT's `option<...>`, and the three list members keep `[]`
/// identity rather than becoming `None` (§7.2 rule 3). Constructing it through the
/// helpers below (never by struct literal from outside) is what keeps the 15
/// always-empty slots empty.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApplyFields {
    /// `title`
    pub title: Option<String>,
    /// `original-title`
    pub original_title: Option<String>,
    /// `overview`
    pub overview: Option<String>,
    /// `actress` - Javdatabase only; always `None` here.
    pub actress: Option<String>,
    /// `release-date`
    pub release_date: Option<String>,
    /// `duration` - Javdatabase only; always `None` here.
    pub duration: Option<i64>,
    /// `javdb-url` - `bgm_url` on both paths (D-01).
    pub javdb_url: Option<String>,
    /// `javdb-score` - **the Bangumi score** (D-01).
    pub javdb_score: Option<f64>,
    /// `javdb-likes` - **the Bangumi collection count** (D-01).
    pub javdb_likes: Option<i64>,
    /// `javdb-thumbnails` - a JSON **string** (a one-element array here).
    pub javdb_thumbnails: Option<String>,
    /// `cover-remote`
    pub cover_remote: Option<String>,
    /// `backdrop-url` - always `None` (Bangumi has no backdrop endpoint).
    pub backdrop_url: Option<String>,
    /// `tmdb-id` - always `None`.
    pub tmdb_id: Option<i64>,
    /// `tmdb-type` - always `None` (`utils.py:85` fills it only for `source == "tmdb"`).
    pub tmdb_type: Option<String>,
    /// `tmdb-season` - always `None`.
    pub tmdb_season: Option<i32>,
    /// `tmdb-episode` - always `None`.
    pub tmdb_episode: Option<i32>,
    /// `episode-title` - always `None`.
    pub episode_title: Option<String>,
    /// `episode-still` - always `None`.
    pub episode_still: Option<String>,
    /// `scraper-source` - `"bangumi"`.
    pub scraper_source: Option<String>,
    /// `source-id`
    pub source_id: Option<String>,
    /// `bangumi-id`
    pub bangumi_id: Option<String>,
    /// `javdb-id` - always `None`.
    pub javdb_id: Option<String>,
    /// `scraper-raw` - `json.dumps(raw, ensure_ascii=False)`.
    pub scraper_raw: Option<String>,
    /// `cast`
    pub cast: Vec<Staff>,
    /// `crew`
    pub crew: Vec<Staff>,
    /// `genre`
    pub genre: Option<String>,
    /// `keywords` - the same string as `genre` for Bangumi (`bangumi_scraper.py:230-231`).
    pub keywords: Option<String>,
    /// `studios` - **always `[]`** (D-02).
    pub studios: Vec<String>,
    /// `tagline` - always `None`.
    pub tagline: Option<String>,
    /// `status` - always `None`.
    pub status: Option<String>,
    /// `content-rating` - always `None`.
    pub content_rating: Option<String>,
}

impl ApplyFields {
    /// The field names that carry data, in WIT order.
    ///
    /// This is the implementer's checklist from `specs/bangumi-javdb.md` §0-Q4: 16
    /// filled and 15 empty for every recorded subject. A list counts as filled only
    /// when it is non-empty, and `Some("")` counts as filled because the projection
    /// turns `""` into `None` first (`_opt` in the golden generator).
    #[must_use]
    pub fn filled_field_names(&self) -> Vec<&'static str> {
        let mut filled = Vec::new();
        for name in APPLY_FIELD_NAMES {
            let has_value = match name {
                "title" => self.title.is_some(),
                "original-title" => self.original_title.is_some(),
                "overview" => self.overview.is_some(),
                "actress" => self.actress.is_some(),
                "release-date" => self.release_date.is_some(),
                "duration" => self.duration.is_some(),
                "javdb-url" => self.javdb_url.is_some(),
                "javdb-score" => self.javdb_score.is_some(),
                "javdb-likes" => self.javdb_likes.is_some(),
                "javdb-thumbnails" => self.javdb_thumbnails.is_some(),
                "cover-remote" => self.cover_remote.is_some(),
                "backdrop-url" => self.backdrop_url.is_some(),
                "tmdb-id" => self.tmdb_id.is_some(),
                "tmdb-type" => self.tmdb_type.is_some(),
                "tmdb-season" => self.tmdb_season.is_some(),
                "tmdb-episode" => self.tmdb_episode.is_some(),
                "episode-title" => self.episode_title.is_some(),
                "episode-still" => self.episode_still.is_some(),
                "scraper-source" => self.scraper_source.is_some(),
                "source-id" => self.source_id.is_some(),
                "bangumi-id" => self.bangumi_id.is_some(),
                "javdb-id" => self.javdb_id.is_some(),
                "scraper-raw" => self.scraper_raw.is_some(),
                "cast" => !self.cast.is_empty(),
                "crew" => !self.crew.is_empty(),
                "genre" => self.genre.is_some(),
                "keywords" => self.keywords.is_some(),
                "studios" => !self.studios.is_empty(),
                "tagline" => self.tagline.is_some(),
                "status" => self.status.is_some(),
                "content-rating" => self.content_rating.is_some(),
                _ => false,
            };
            if has_value {
                filled.push(name);
            }
        }
        filled
    }

    /// The JSON shape the golden records, for a byte-level comparison.
    ///
    /// Key order follows [`APPLY_FIELD_NAMES`], which is the WIT declaration order,
    /// because the golden files are written with `sort_keys=True` but the comparison
    /// in `tests/` is field by field; keeping a stable order here makes a diff
    /// readable when one field moves.
    #[must_use]
    pub fn to_json(&self) -> Json {
        fn opt(value: &Option<String>) -> Json {
            match value {
                Some(text) => Json::String(text.clone()),
                None => Json::Null,
            }
        }
        fn staff(list: &[Staff]) -> Json {
            Json::Array(
                list.iter()
                    .map(|member| {
                        Json::object([
                            ("name", Json::String(member.name.clone())),
                            ("role", opt(&member.role)),
                            ("job", opt(&member.job)),
                            ("department", opt(&member.department)),
                            ("person-id", Json::Null),
                            ("profile-path", Json::Null),
                            ("source", Json::String(member.source.to_string())),
                        ])
                    })
                    .collect(),
            )
        }
        Json::object([
            ("title", opt(&self.title)),
            ("original-title", opt(&self.original_title)),
            ("overview", opt(&self.overview)),
            ("actress", opt(&self.actress)),
            ("release-date", opt(&self.release_date)),
            ("duration", self.duration.map_or(Json::Null, Json::Int)),
            ("javdb-url", opt(&self.javdb_url)),
            (
                "javdb-score",
                self.javdb_score.map_or(Json::Null, Json::Float),
            ),
            (
                "javdb-likes",
                self.javdb_likes.map_or(Json::Null, Json::Int),
            ),
            ("javdb-thumbnails", opt(&self.javdb_thumbnails)),
            ("cover-remote", opt(&self.cover_remote)),
            ("backdrop-url", opt(&self.backdrop_url)),
            ("tmdb-id", self.tmdb_id.map_or(Json::Null, Json::Int)),
            ("tmdb-type", opt(&self.tmdb_type)),
            (
                "tmdb-season",
                self.tmdb_season
                    .map_or(Json::Null, |value| Json::Int(i64::from(value))),
            ),
            (
                "tmdb-episode",
                self.tmdb_episode
                    .map_or(Json::Null, |value| Json::Int(i64::from(value))),
            ),
            ("episode-title", opt(&self.episode_title)),
            ("episode-still", opt(&self.episode_still)),
            ("scraper-source", opt(&self.scraper_source)),
            ("source-id", opt(&self.source_id)),
            ("bangumi-id", opt(&self.bangumi_id)),
            ("javdb-id", opt(&self.javdb_id)),
            ("scraper-raw", opt(&self.scraper_raw)),
            ("cast", staff(&self.cast)),
            ("crew", staff(&self.crew)),
            ("genre", opt(&self.genre)),
            ("keywords", opt(&self.keywords)),
            (
                "studios",
                Json::Array(self.studios.iter().cloned().map(Json::String).collect()),
            ),
            ("tagline", opt(&self.tagline)),
            ("status", opt(&self.status)),
            ("content-rating", opt(&self.content_rating)),
        ])
    }
}

/// `utils.py:40-50` - `_thumbnail_json`.
///
/// `raw['javdb_thumbnails']` wins when present (Javdatabase writes it as a JSON
/// string); otherwise the three single-image fields are de-duplicated in order
/// `thumbnail_url, still_url, episode_still_url`. Bangumi's
/// `normalize_result` sets all three to the poster (`bangumi_scraper.py:225-227`),
/// so the result is a one-element array - and `""` when there is no poster at all
/// (`utils.py:50`), which `_opt` then turns into `null`.
#[must_use]
pub fn thumbnail_json(
    thumbnail_url: Option<&str>,
    still_url: Option<&str>,
    episode_still_url: Option<&str>,
) -> String {
    let mut thumbs: Vec<&str> = Vec::new();
    for url in [thumbnail_url, still_url, episode_still_url]
        .into_iter()
        .flatten()
    {
        if !url.is_empty() && !thumbs.contains(&url) {
            thumbs.push(url);
        }
    }
    if thumbs.is_empty() {
        return String::new();
    }
    let value = Json::Array(
        thumbs
            .iter()
            .map(|url| Json::String((*url).to_string()))
            .collect(),
    );
    py_json_dumps(&value)
}

/// `_opt`: `None` and `""` both become `None`; everything else passes through.
fn opt(text: Option<&str>) -> Option<String> {
    match text {
        Some("") | None => None,
        Some(value) => Some(value.to_string()),
    }
}

/// `bangumi_scraper.normalize_result` (`bangumi_scraper.py:211-234`) collapsed into
/// the `apply-fields` record.
///
/// The intermediate `ScrapeResult` is not modelled because nothing between it and
/// `apply-fields` is observable: `scrape_result_to_legacy` reads exactly the fields
/// listed here. Each one is commented with the Python line that produces it.
#[must_use]
pub fn apply_fields_from_detail(detail: &DetailRow) -> ApplyFields {
    let poster = detail.poster_url.as_deref();
    // `genres = [g.strip() for g in str(raw["genre"]).split(",") if g.strip()]`
    let genres: Vec<String> = detail
        .genre
        .as_deref()
        .map(|genre| {
            genre
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    ApplyFields {
        // `result.title or raw.get("title", "")`, then `_opt`.
        title: opt(Some(detail.title.as_str())),
        // `result.original_title or raw.get("original_title") or ""`
        original_title: opt(Some(detail.original_title.as_str())),
        // `result.overview or raw.get("overview") or ""`
        overview: opt(Some(detail.overview.as_str())),
        // `raw.get("actress") or ""` - Bangumi never sets it.
        actress: None,
        // `raw.get("release_date") or raw.get("date") or ""`
        release_date: opt(detail.release_date.as_deref()),
        // `raw.get("runtime") or raw.get("duration")` - neither exists for Bangumi.
        duration: None,
        // `raw.get("javdb_url") or raw.get("bgm_url") or ""` - D-01.
        javdb_url: opt(Some(detail.bgm_url.as_str())),
        // `raw.get("score") or raw.get("javdb_score")` - the **Bangumi** score (D-01).
        javdb_score: detail.score_f64(),
        // `raw.get("votes") or raw.get("collection_total") or raw.get("javdb_likes")`
        javdb_likes: detail.votes_i64().or(Some(detail.collection_total)),
        // `_thumbnail_json(result)` with all three URL fields = poster.
        javdb_thumbnails: opt(Some(&thumbnail_json(poster, poster, None)[..])),
        // `result.cover_url or result.poster_url or raw.get("cover_remote") or raw.get("poster_url") or ""`
        cover_remote: opt(poster),
        backdrop_url: None,
        tmdb_id: None,
        tmdb_type: None,
        tmdb_season: None,
        tmdb_episode: None,
        episode_title: None,
        episode_still: None,
        scraper_source: Some("bangumi".to_string()),
        source_id: opt(Some(detail.source_id.as_str())),
        // `result.bangumi_id` = `source_id` (`bangumi_scraper.py:232`).
        bangumi_id: opt(Some(detail.source_id.as_str())),
        javdb_id: None,
        // `json.dumps(raw, ensure_ascii=False)` where `raw` is the *detail dict*
        // returned by `fetch_bangumi_detail` - the same dict that gets cached, so
        // the two payloads are byte-identical (`normalize_result` sets `raw=raw`).
        scraper_raw: Some(py_json_dumps(&crate::plugin::detail_cache_json(detail))),
        cast: detail.cast.clone(),
        crew: detail.crew.clone(),
        // `", ".join(result.genres) if result.genres else ""`
        genre: opt(Some(&genres.join(", ")[..])),
        // `", ".join(result.tags) if result.tags else ""` - tags == genres for Bangumi.
        keywords: opt(Some(&genres.join(", ")[..])),
        // D-02: always empty; `动画制作` is in `crew` with job `Studio`.
        studios: Vec::new(),
        tagline: None,
        status: None,
        content_rating: None,
    }
}

/// The same projection for a **search** row, used only by `resolve`'s candidate
/// path when the detail fetch fails. The frozen Python never produces
/// `apply-fields` from a search row, so this exists solely to keep
/// [`crate::plugin::Resolved`] total; it is `None` in every golden scenario.
#[must_use]
pub fn apply_fields_from_search_row(row: &SearchRow) -> ApplyFields {
    ApplyFields {
        title: opt(Some(row.title.as_str())),
        original_title: opt(Some(row.original_title.as_str())),
        overview: opt(Some(row.overview.as_str())),
        actress: None,
        release_date: opt(row.release_date.as_deref()),
        duration: None,
        javdb_url: opt(row.bgm_url.as_deref()),
        javdb_score: row.score_f64(),
        javdb_likes: row.votes_i64(),
        javdb_thumbnails: opt(Some(
            &thumbnail_json(row.poster_url.as_deref(), row.poster_url.as_deref(), None)[..],
        )),
        cover_remote: opt(row.poster_url.as_deref()),
        backdrop_url: None,
        tmdb_id: None,
        tmdb_type: None,
        tmdb_season: None,
        tmdb_episode: None,
        episode_title: None,
        episode_still: None,
        scraper_source: Some("bangumi".to_string()),
        source_id: opt(Some(row.source_id.as_str())),
        bangumi_id: opt(Some(row.source_id.as_str())),
        javdb_id: None,
        scraper_raw: Some(py_json_dumps(&crate::plugin::search_row_cache_json(row))),
        cast: Vec::new(),
        crew: Vec::new(),
        genre: None,
        keywords: None,
        studios: Vec::new(),
        tagline: None,
        status: None,
        content_rating: None,
    }
}

/// `parse_year` (`scrapers/base.py:192-196`): the first four characters when they
/// are all digits.
#[must_use]
pub fn parse_year(value: Option<&str>) -> Option<i32> {
    let text = value.unwrap_or("");
    let head: String = text.chars().take(4).collect();
    if head.chars().count() == 4 && head.chars().all(|ch| ch.is_ascii_digit()) {
        head.parse().ok()
    } else {
        None
    }
}

/// `compact_staff` (`scrapers/base.py:211-213`): rebuild each member with
/// `source="bangumi"` and drop the ones whose name is empty.
#[must_use]
pub fn compact_staff(items: &[Staff]) -> Vec<Staff> {
    items
        .iter()
        .filter(|item| !item.name.trim().is_empty())
        .map(|item| Staff {
            name: item.name.clone(),
            role: item.role.clone().filter(|value| !value.is_empty()),
            job: item.job.clone().filter(|value| !value.is_empty()),
            department: item.department.clone().filter(|value| !value.is_empty()),
            source: "bangumi",
        })
        .collect()
}

/// The `clean_title` a folder contributes, used by `resolve` to run
/// `candidate_title_matches` (`bangumi_scraper.py:89`).
#[must_use]
pub fn clean_title_of(search_name: &str, code: &str) -> String {
    let fallback = vec![search_name.to_string(), code.to_string()];
    crate::naming::clean_search_title(search_name, &fallback)
}

/// Exposed for the replay tests: the folder-name normalisation the matcher uses.
#[must_use]
pub fn normalized_folder_name(name: &str) -> String {
    clean_folder_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::project_detail_row;

    fn detail_from(json: &str) -> DetailRow {
        let value = crate::json::parse(json).expect("fixture JSON parses");
        project_detail_row("8", &value)
    }

    #[test]
    fn parse_year_takes_the_first_four_digits() {
        assert_eq!(parse_year(Some("2008-04-06")), Some(2008));
        assert_eq!(parse_year(Some("1991-10-02")), Some(1991));
        assert_eq!(parse_year(Some("abc")), None);
        assert_eq!(parse_year(Some("")), None);
        assert_eq!(parse_year(None), None);
    }

    #[test]
    fn thumbnail_json_is_a_json_string_not_an_array() {
        assert_eq!(
            thumbnail_json(Some("https://x/a.jpg"), Some("https://x/a.jpg"), None),
            r#"["https://x/a.jpg"]"#
        );
        assert_eq!(thumbnail_json(None, None, None), "");
        assert_eq!(
            thumbnail_json(Some("a"), Some("b"), Some("a")),
            r#"["a", "b"]"#,
            "de-duplicated in field order"
        );
    }

    #[test]
    fn empty_strings_become_none_but_lists_stay_lists() {
        let detail = detail_from(
            r#"{"id": 1, "type": 2, "name": "", "name_cn": "", "summary": "",
                "images": {}, "rating": {}, "collection": {}, "tags": [], "infobox": []}"#,
        );
        let fields = apply_fields_from_detail(&detail);
        // `_opt` turns "" into null, so the three string slots are empty...
        assert!(fields.title.is_none());
        assert!(fields.original_title.is_none());
        assert!(fields.overview.is_none());
        // ...while the three list slots keep their identity.
        assert!(fields.cast.is_empty());
        assert!(fields.crew.is_empty());
        assert!(fields.studios.is_empty());
    }

    #[test]
    fn studios_stays_empty_and_animation_production_is_crew() {
        // D-02, pinned as a behaviour rather than as a comment.
        let detail = detail_from(
            r#"{"id": 8, "type": 2, "name": "x", "name_cn": "y", "summary": "",
                "images": {}, "rating": {}, "collection": {}, "tags": [],
                "infobox": [{"key": "动画制作", "value": "サンライズ"}]}"#,
        );
        let fields = apply_fields_from_detail(&detail);
        assert!(
            fields.studios.is_empty(),
            "Bangumi never fills `studios` (D-02)"
        );
        assert_eq!(fields.crew.len(), 1);
        assert_eq!(fields.crew[0].job.as_deref(), Some("Studio"));
        assert_eq!(fields.crew[0].department.as_deref(), Some("动画制作"));
    }

    #[test]
    fn filled_field_names_follow_the_wit_order() {
        let detail = detail_from(
            r#"{"id": 8, "type": 2, "name": "n", "name_cn": "c", "summary": "s",
                "images": {"large": "https://lain.bgm.tv/x.jpg"}, "rating": {"score": 8.3, "total": 18960},
                "collection": {"collect": 29959}, "tags": [{"name": "t"}],
                "infobox": [{"key": "导演", "value": "d"}], "date": "2008-04-06"}"#,
        );
        let names = apply_fields_from_detail(&detail).filled_field_names();
        assert_eq!(
            names,
            vec![
                "title",
                "original-title",
                "overview",
                "release-date",
                "javdb-url",
                "javdb-score",
                "javdb-likes",
                "javdb-thumbnails",
                "cover-remote",
                "scraper-source",
                "source-id",
                "bangumi-id",
                "scraper-raw",
                "crew",
                "genre",
                "keywords"
            ]
        );
    }
}
