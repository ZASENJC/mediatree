use serde::Serialize;
use serde_json::{Map, Value};

use crate::bindings::types::ScrapeError;
use crate::PluginError;

/// Writes a WIT value as JSON: field names as in the WIT (`source-id`), a missing `option`
/// as a missing key, and a `list` always as an array, because metadata tells an empty list
/// from an absent field.
pub fn from_wit(value: &impl Serialize) -> Result<Value, PluginError> {
    serde_json::to_value(value)
        .map(rename)
        .map_err(|error| PluginError::Trapped(format!("无法转换插件返回值：{error}")))
}

fn rename(value: Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(name, value)| (name.replace('_', "-"), rename(value)))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(rename).collect()),
        other => other,
    }
}

pub fn scrape_error(error: ScrapeError) -> PluginError {
    let (code, message) = match error {
        ScrapeError::NotFound => ("not-found", "上游没有匹配结果".to_string()),
        ScrapeError::RateLimited(seconds) => {
            ("rate-limited", format!("上游限流，建议 {seconds} 秒后重试"))
        }
        ScrapeError::Unauthorized => ("unauthorized", "上游鉴权失败（凭据缺失或无效）".to_string()),
        ScrapeError::Upstream(message) => ("upstream", message),
        ScrapeError::InvalidInput(message) => ("invalid-input", message),
    };
    PluginError::Scrape { code, message }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::bindings::types::{ApplyFields, Episode, Resolved, Staff};

    fn staff(name: &str) -> Staff {
        Staff {
            name: name.to_string(),
            role: None,
            job: Some("Director".to_string()),
            department: None,
            person_id: Some("525".to_string()),
            profile_path: None,
            source: None,
        }
    }

    fn fields() -> ApplyFields {
        ApplyFields {
            title: None,
            original_title: None,
            overview: None,
            actress: None,
            release_date: None,
            duration: None,
            javdb_url: None,
            javdb_score: None,
            javdb_likes: None,
            javdb_thumbnails: None,
            cover_remote: None,
            backdrop_url: None,
            tmdb_id: None,
            tmdb_type: None,
            tmdb_season: None,
            tmdb_episode: None,
            episode_title: None,
            episode_still: None,
            scraper_source: None,
            source_id: None,
            bangumi_id: None,
            javdb_id: None,
            scraper_raw: None,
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

    #[test]
    fn empty_lists_stay_and_empty_options_go() {
        let resolved = Resolved {
            fields: fields(),
            exact_match: true,
            search_match_passed: false,
        };
        assert_eq!(
            from_wit(&resolved).unwrap(),
            json!({
                "fields": { "cast": [], "crew": [], "studios": [] },
                "exact-match": true,
                "search-match-passed": false,
            })
        );
        let episode = Episode {
            season: 1,
            episode: 2,
            title: None,
            overview: None,
            still_url: None,
            cast: Vec::new(),
            crew: vec![staff("a")],
        };
        assert_eq!(
            from_wit(&episode).unwrap(),
            json!({
                "season": 1,
                "episode": 2,
                "cast": [],
                "crew": [{ "name": "a", "job": "Director", "person-id": "525" }],
            })
        );
    }

    #[test]
    fn values_are_not_touched() {
        let filled = ApplyFields {
            tmdb_id: Some(603),
            javdb_score: Some(4.5),
            scraper_raw: Some(r#"{"original_title": null}"#.to_string()),
            studios: vec!["a_b".to_string()],
            ..fields()
        };
        assert_eq!(
            from_wit(&filled).unwrap(),
            json!({
                "tmdb-id": 603,
                "javdb-score": 4.5,
                "scraper-raw": r#"{"original_title": null}"#,
                "cast": [],
                "crew": [],
                "studios": ["a_b"],
            })
        );
    }
}
