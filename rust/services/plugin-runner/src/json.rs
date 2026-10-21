//! JSON shape of the WIT value types.
//!
//! The WIT boundary is the contract (`rust/plugins/wit/mediatree-scraper.wit`);
//! the callers inside this process are Rust modules that want ordinary JSON, so
//! this module is the one place that turns generated Component Model values into
//! `serde_json` and back.
//!
//! **The JSON key names are the WIT field names verbatim, kebab-case included**
//! (`original-title`, `search-match-passed`, …). That is deliberate: a field name
//! in a payload and a field name in the contract must never diverge, and a
//! test (`json::tests::apply_fields_keys_match_the_wit_contract`) pins the exact
//! key set. `docs/rust-refactor/03-contracts.md` section 8 is the authority for
//! what each field means.

use serde::{Deserialize, Serialize};

use crate::bindings::value_types as wit;
use crate::runtime::PluginError;

/// One person credit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StaffJson {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    #[serde(rename = "person-id", skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    #[serde(rename = "profile-path", skip_serializing_if = "Option::is_none")]
    pub profile_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// A search hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateJson {
    pub source: String,
    #[serde(rename = "source-id")]
    pub source_id: String,
    pub title: String,
    #[serde(rename = "original-title", skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    #[serde(rename = "media-type", skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(rename = "poster-url", skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    #[serde(rename = "backdrop-url", skip_serializing_if = "Option::is_none")]
    pub backdrop_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(rename = "raw-json", skip_serializing_if = "Option::is_none")]
    pub raw_json: Option<String>,
}

/// The 31 fields `scanner._apply_scraped_data` consumes.
///
/// `None` means "leave the column alone" for `apply-fields`; the metadata layer
/// owns the COALESCE/NULLIF rules (B3b), this type only carries the values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApplyFieldsJson {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(rename = "original-title", skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actress: Option<String>,
    #[serde(rename = "release-date", skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<i64>,
    #[serde(rename = "javdb-url", skip_serializing_if = "Option::is_none")]
    pub javdb_url: Option<String>,
    #[serde(rename = "javdb-score", skip_serializing_if = "Option::is_none")]
    pub javdb_score: Option<f64>,
    #[serde(rename = "javdb-likes", skip_serializing_if = "Option::is_none")]
    pub javdb_likes: Option<i64>,
    #[serde(rename = "javdb-thumbnails", skip_serializing_if = "Option::is_none")]
    pub javdb_thumbnails: Option<String>,
    #[serde(rename = "cover-remote", skip_serializing_if = "Option::is_none")]
    pub cover_remote: Option<String>,
    #[serde(rename = "backdrop-url", skip_serializing_if = "Option::is_none")]
    pub backdrop_url: Option<String>,
    #[serde(rename = "tmdb-id", skip_serializing_if = "Option::is_none")]
    pub tmdb_id: Option<i64>,
    #[serde(rename = "tmdb-type", skip_serializing_if = "Option::is_none")]
    pub tmdb_type: Option<String>,
    #[serde(rename = "tmdb-season", skip_serializing_if = "Option::is_none")]
    pub tmdb_season: Option<i32>,
    #[serde(rename = "tmdb-episode", skip_serializing_if = "Option::is_none")]
    pub tmdb_episode: Option<i32>,
    #[serde(rename = "episode-title", skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    #[serde(rename = "episode-still", skip_serializing_if = "Option::is_none")]
    pub episode_still: Option<String>,
    #[serde(rename = "scraper-source", skip_serializing_if = "Option::is_none")]
    pub scraper_source: Option<String>,
    #[serde(rename = "source-id", skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(rename = "bangumi-id", skip_serializing_if = "Option::is_none")]
    pub bangumi_id: Option<String>,
    #[serde(rename = "javdb-id", skip_serializing_if = "Option::is_none")]
    pub javdb_id: Option<String>,
    #[serde(rename = "scraper-raw", skip_serializing_if = "Option::is_none")]
    pub scraper_raw: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cast: Vec<StaffJson>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crew: Vec<StaffJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub studios: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tagline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(rename = "content-rating", skip_serializing_if = "Option::is_none")]
    pub content_rating: Option<String>,
}

/// A resolved scrape: fields plus the two acceptance flags metadata reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedJson {
    pub fields: ApplyFieldsJson,
    #[serde(rename = "exact-match")]
    pub exact_match: bool,
    #[serde(rename = "search-match-passed")]
    pub search_match_passed: bool,
}

/// One episode row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpisodeJson {
    pub season: i32,
    pub episode: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    #[serde(rename = "still-url", skip_serializing_if = "Option::is_none")]
    pub still_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cast: Vec<StaffJson>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crew: Vec<StaffJson>,
}

// --------------------------------------------------------------------------- //
// conversions
// --------------------------------------------------------------------------- //

fn staff_to_json(staff: wit::Staff) -> StaffJson {
    StaffJson {
        name: staff.name,
        role: staff.role,
        job: staff.job,
        department: staff.department,
        person_id: staff.person_id,
        profile_path: staff.profile_path,
        source: staff.source,
    }
}

pub fn candidate_to_json(candidate: wit::Candidate) -> serde_json::Value {
    let value = CandidateJson {
        source: candidate.source,
        source_id: candidate.source_id,
        title: candidate.title,
        original_title: candidate.original_title,
        year: candidate.year,
        media_type: candidate.media_type,
        poster_url: candidate.poster_url,
        backdrop_url: candidate.backdrop_url,
        overview: candidate.overview,
        score: candidate.score,
        raw_json: candidate.raw_json,
    };
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

pub fn apply_fields_to_json(fields: wit::ApplyFields) -> serde_json::Value {
    let value = ApplyFieldsJson {
        title: fields.title,
        original_title: fields.original_title,
        overview: fields.overview,
        actress: fields.actress,
        release_date: fields.release_date,
        duration: fields.duration,
        javdb_url: fields.javdb_url,
        javdb_score: fields.javdb_score,
        javdb_likes: fields.javdb_likes,
        javdb_thumbnails: fields.javdb_thumbnails,
        cover_remote: fields.cover_remote,
        backdrop_url: fields.backdrop_url,
        tmdb_id: fields.tmdb_id,
        tmdb_type: fields.tmdb_type,
        tmdb_season: fields.tmdb_season,
        tmdb_episode: fields.tmdb_episode,
        episode_title: fields.episode_title,
        episode_still: fields.episode_still,
        scraper_source: fields.scraper_source,
        source_id: fields.source_id,
        bangumi_id: fields.bangumi_id,
        javdb_id: fields.javdb_id,
        scraper_raw: fields.scraper_raw,
        cast: fields.cast.into_iter().map(staff_to_json).collect(),
        crew: fields.crew.into_iter().map(staff_to_json).collect(),
        genre: fields.genre,
        keywords: fields.keywords,
        studios: fields.studios,
        tagline: fields.tagline,
        status: fields.status,
        content_rating: fields.content_rating,
    };
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

pub fn resolved_to_json(resolved: wit::Resolved) -> serde_json::Value {
    let fields =
        ApplyFieldsJson::deserialize(apply_fields_to_json(resolved.fields)).unwrap_or_default();
    let value = ResolvedJson {
        fields,
        exact_match: resolved.exact_match,
        search_match_passed: resolved.search_match_passed,
    };
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

pub fn episode_to_json(episode: wit::Episode) -> serde_json::Value {
    let value = EpisodeJson {
        season: episode.season,
        episode: episode.episode,
        title: episode.title,
        overview: episode.overview,
        still_url: episode.still_url,
        cast: episode.cast.into_iter().map(staff_to_json).collect(),
        crew: episode.crew.into_iter().map(staff_to_json).collect(),
    };
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// Parse JSON the plugin returned, falling back to a JSON `null` so a malformed
/// `extras` payload cannot turn into a panic.
pub fn parse_or_null(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or(serde_json::Value::Null)
}

/// Turn a guest `scrape-error` into the caller-facing error.
///
/// The five variants map onto stable `code` strings so the metadata layer can
/// branch without parsing prose (`rate-limited` carries the retry hint).
pub fn scrape_error_to_plugin_error(error: wit::ScrapeError) -> PluginError {
    let (code, message) = match error {
        wit::ScrapeError::NotFound => ("not-found", "上游没有匹配结果".to_string()),
        wit::ScrapeError::RateLimited(seconds) => {
            ("rate-limited", format!("上游限流，建议 {seconds} 秒后重试"))
        }
        wit::ScrapeError::Unauthorized => {
            ("unauthorized", "上游鉴权失败（凭据缺失或无效）".to_string())
        }
        wit::ScrapeError::Upstream(detail) => ("upstream", detail),
        wit::ScrapeError::InvalidInput(detail) => ("invalid-input", detail),
    };
    PluginError::Scrape {
        code: code.to_string(),
        message,
    }
}

/// Encode a [`PluginError`] as a single string for the single-flight table,
/// which only carries `Result<String, String>`.
pub fn serialize_plugin_error(error: PluginError) -> String {
    match error {
        PluginError::Manifest(message) => format!("manifest\u{1f}{message}"),
        PluginError::Load(message) => format!("load\u{1f}{message}"),
        PluginError::ResourceExhausted(message) => format!("resource\u{1f}{message}"),
        PluginError::Scrape { code, message } => format!("scrape:{code}\u{1f}{message}"),
        PluginError::Trapped(message) => format!("trapped\u{1f}{message}"),
    }
}

/// Inverse of [`serialize_plugin_error`].
pub fn deserialize_plugin_error(text: &str) -> PluginError {
    let (tag, message) = text.split_once('\u{1f}').unwrap_or(("trapped", text));
    match tag {
        "manifest" => PluginError::Manifest(message.to_string()),
        "load" => PluginError::Load(message.to_string()),
        "resource" => PluginError::ResourceExhausted(message.to_string()),
        "trapped" => PluginError::Trapped(message.to_string()),
        other => {
            let code = other.strip_prefix("scrape:").unwrap_or(other);
            PluginError::Scrape {
                code: code.to_string(),
                message: message.to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key `apply-fields` can emit, per `03-contracts.md` section 8. A
    /// field added to the WIT without being added here would make metadata
    /// silently ignore it, so the test pins the set.
    const APPLY_FIELDS_KEYS: &[&str] = &[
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

    fn populated_fields() -> ApplyFieldsJson {
        ApplyFieldsJson {
            title: Some("Oppenheimer".into()),
            original_title: Some("Oppenheimer".into()),
            overview: Some("overview".into()),
            actress: Some("actress".into()),
            release_date: Some("2023-07-19".into()),
            duration: Some(181),
            javdb_url: Some("https://www.javdatabase.com/movies/abc".into()),
            javdb_score: Some(4.5),
            javdb_likes: Some(1234),
            javdb_thumbnails: Some("[\"a\",\"b\"]".into()),
            cover_remote: Some("https://image.tmdb.org/a.jpg".into()),
            backdrop_url: Some("https://image.tmdb.org/b.jpg".into()),
            tmdb_id: Some(872_585),
            tmdb_type: Some("movie".into()),
            tmdb_season: Some(1),
            tmdb_episode: Some(2),
            episode_title: Some("ep".into()),
            episode_still: Some("still.jpg".into()),
            scraper_source: Some("tmdb".into()),
            source_id: Some("872585".into()),
            bangumi_id: Some("8".into()),
            javdb_id: Some("abc".into()),
            scraper_raw: Some("{\"k\": \"v\"}".into()),
            cast: vec![StaffJson {
                name: "Cillian Murphy".into(),
                role: Some("Oppenheimer".into()),
                job: None,
                department: None,
                person_id: Some("1".into()),
                profile_path: None,
                source: Some("tmdb".into()),
            }],
            // Every optional field must be populated here: an empty `crew` and a
            // `None` `keywords` are omitted from the JSON (see the next test), and
            // the key-set assertion is only meaningful for the full form.
            crew: vec![StaffJson {
                name: "Christopher Nolan".into(),
                role: None,
                job: Some("Director".into()),
                department: Some("Directing".into()),
                person_id: Some("525".into()),
                profile_path: Some("/nolan.jpg".into()),
                source: Some("tmdb".into()),
            }],
            genre: Some("Drama".into()),
            keywords: Some("physics, bomb".into()),
            studios: vec!["Universal".into()],
            tagline: Some("The world forever changes.".into()),
            status: Some("Released".into()),
            content_rating: Some("R".into()),
        }
    }

    #[test]
    fn apply_fields_keys_match_the_wit_contract() {
        let value = serde_json::to_value(populated_fields()).expect("serialize");
        let object = value.as_object().expect("object");
        let mut actual: Vec<&str> = object.keys().map(String::as_str).collect();
        actual.sort_unstable();
        let mut expected: Vec<&str> = APPLY_FIELDS_KEYS.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected);
    }

    #[test]
    fn absent_optional_fields_are_omitted_not_null() {
        // Metadata distinguishes "leave the column alone" (absent) from "write
        // NULL", so an all-default struct must serialize to `{}`.
        let value = serde_json::to_value(ApplyFieldsJson::default()).expect("serialize");
        assert_eq!(value, serde_json::json!({}));
    }

    #[test]
    fn staff_uses_the_wit_field_names() {
        let staff = StaffJson {
            name: "n".into(),
            role: None,
            job: Some("Director".into()),
            department: Some("Directing".into()),
            person_id: Some("525".into()),
            profile_path: Some("/p.jpg".into()),
            source: Some("tmdb".into()),
        };
        let value = serde_json::to_value(staff).expect("serialize");
        assert_eq!(value["person-id"], "525");
        assert_eq!(value["profile-path"], "/p.jpg");
        assert!(value.get("role").is_none(), "None is omitted");
    }

    #[test]
    fn resolved_carries_both_acceptance_flags() {
        let value = serde_json::to_value(ResolvedJson {
            fields: ApplyFieldsJson::default(),
            exact_match: true,
            search_match_passed: false,
        })
        .expect("serialize");
        assert_eq!(value["exact-match"], true);
        assert_eq!(value["search-match-passed"], false);
        assert_eq!(value["fields"], serde_json::json!({}));
    }

    #[test]
    fn scrape_errors_map_to_stable_codes() {
        let limited = scrape_error_to_plugin_error(wit::ScrapeError::RateLimited(7));
        assert!(matches!(limited, PluginError::Scrape { ref code, .. } if code == "rate-limited"));
        assert!(limited.to_string().contains('7'));

        let upstream = scrape_error_to_plugin_error(wit::ScrapeError::Upstream("boom".into()));
        assert!(matches!(upstream, PluginError::Scrape { ref code, .. } if code == "upstream"));
    }

    #[test]
    fn plugin_errors_round_trip_through_the_single_flight_encoding() {
        for original in [
            PluginError::Manifest("m".into()),
            PluginError::Load("l".into()),
            PluginError::ResourceExhausted("r".into()),
            PluginError::Trapped("t".into()),
            PluginError::Scrape {
                code: "rate-limited".into(),
                message: "wait".into(),
            },
        ] {
            let encoded = serialize_plugin_error(original.clone());
            assert_eq!(deserialize_plugin_error(&encoded), original);
        }
    }
}
