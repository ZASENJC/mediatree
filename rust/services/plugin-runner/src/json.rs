use std::io::{self, Write};

use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::value::RawValue;

use crate::bindings::types::{self, ScrapeError};
use crate::PluginError;

/// The most a plugin may return, as JSON. The metadata module reads no more than 16 MiB,
/// which includes the envelope.
const MAX_ANSWER: usize = 16 * 1024 * 1024 - 1024;
/// Error messages end up in logs and on screen.
const MAX_MESSAGE_CHARS: usize = 2000;

/// Writes a value returned by the plugin, once it is known to be small enough.
pub fn text(value: &impl Serialize) -> Result<Box<RawValue>, PluginError> {
    let failed = |error: serde_json::Error| {
        if error.is_io() {
            too_large()
        } else {
            PluginError::Trapped(format!("无法转换插件返回值：{error}"))
        }
    };
    let mut size = Size(0);
    serde_json::to_writer(&mut size, value).map_err(failed)?;
    let mut text = Vec::with_capacity(size.0);
    serde_json::to_writer(&mut text, value).map_err(failed)?;
    String::from_utf8(text)
        .map_err(serde::ser::Error::custom)
        .and_then(RawValue::from_string)
        .map_err(failed)
}

/// Passes on JSON the plugin wrote itself. Text that is not JSON has always become `null`.
pub fn written_by_plugin(text: String) -> Result<Box<RawValue>, PluginError> {
    if text.len() > MAX_ANSWER {
        return Err(too_large());
    }
    Ok(RawValue::from_string(text).unwrap_or_else(|_| RawValue::NULL.to_owned()))
}

fn too_large() -> PluginError {
    PluginError::ResourceExhausted("插件返回的内容超过 16 MiB".to_string())
}

pub fn scrape_error(error: ScrapeError) -> PluginError {
    let short = |message: String| message.chars().take(MAX_MESSAGE_CHARS).collect();
    let (code, message) = match error {
        ScrapeError::NotFound => ("not-found", "上游没有匹配结果".to_string()),
        ScrapeError::RateLimited(seconds) => {
            ("rate-limited", format!("上游限流，建议 {seconds} 秒后重试"))
        }
        ScrapeError::Unauthorized => ("unauthorized", "上游鉴权失败（凭据缺失或无效）".to_string()),
        ScrapeError::Upstream(message) => ("upstream", short(message)),
        ScrapeError::InvalidInput(message) => ("invalid-input", short(message)),
    };
    PluginError::Scrape { code, message }
}

/// Counts what is written, up to [`MAX_ANSWER`].
struct Size(usize);

impl Write for Size {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        if self.0 > MAX_ANSWER {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Whether a field is left out: a missing `option`, and a number JSON cannot express. A
/// `list` is always written, because metadata tells an empty list from an absent field.
trait Field {
    fn is_absent(&self) -> bool {
        false
    }
}

impl Field for String {}
impl Field for bool {}
impl Field for i32 {}
impl Field for i64 {}
impl Field for types::ApplyFields {}
impl<T> Field for Vec<T> {}

impl Field for f64 {
    fn is_absent(&self) -> bool {
        !self.is_finite()
    }
}

impl<T: Field> Field for Option<T> {
    fn is_absent(&self) -> bool {
        self.as_ref().is_none_or(Field::is_absent)
    }
}

/// Serializes a WIT record under its WIT field names (`source-id`). A field missing here does
/// not compile.
macro_rules! record {
    ($name:ident: $($field:ident)+) => {
        impl Serialize for types::$name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let Self { $($field),+ } = self;
                let mut record = serializer.serialize_map(None)?;
                $(if !$field.is_absent() {
                    record.serialize_entry(&stringify!($field).replace('_', "-"), $field)?;
                })+
                record.end()
            }
        }
    };
}

record!(Staff: name role job department person_id profile_path source);
record!(Candidate: source source_id title original_title year media_type poster_url
    backdrop_url overview score raw_json);
record!(ApplyFields: title original_title overview actress release_date duration javdb_url
    javdb_score javdb_likes javdb_thumbnails cover_remote backdrop_url tmdb_id tmdb_type
    tmdb_season tmdb_episode episode_title episode_still scraper_source source_id bangumi_id
    javdb_id scraper_raw cast crew genre keywords studios tagline status content_rating);
record!(Resolved: fields exact_match search_match_passed);
record!(Episode: season episode title overview still_url cast crew);

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::bindings::types::{ApplyFields, Episode, Resolved, Staff};

    fn written(value: &impl Serialize) -> Value {
        serde_json::from_str(text(value).unwrap().get()).unwrap()
    }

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
            written(&resolved),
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
            written(&episode),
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
            written(&filled),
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

    #[test]
    fn a_number_json_cannot_express_is_left_out() {
        let unscored = ApplyFields {
            javdb_score: Some(f64::NAN),
            ..fields()
        };
        assert_eq!(written(&unscored), written(&fields()));
    }

    #[test]
    fn an_answer_is_measured_as_json() {
        assert!(text(&"a".repeat(MAX_ANSWER - 2)).is_ok());
        assert_eq!(text(&"a".repeat(MAX_ANSWER - 1)).unwrap_err(), too_large());
        // One byte in the plugin, six in JSON.
        let escaped = "\u{1}".repeat(MAX_ANSWER / 6 + 1);
        assert_eq!(text(&escaped).unwrap_err(), too_large());
    }

    #[test]
    fn json_written_by_the_plugin_is_passed_on_and_anything_else_is_null() {
        let passed = |text: &str| written_by_plugin(text.to_string()).unwrap().to_string();
        assert_eq!(passed(r#" {"a": [1, null]} "#), r#"{"a": [1, null]}"#);
        assert_eq!(passed("not json"), "null");
        let large = format!("[{}0]", "0,".repeat(MAX_ANSWER / 2));
        assert_eq!(written_by_plugin(large).unwrap_err(), too_large());
    }

    #[test]
    fn messages_are_cut_short() {
        let error = scrape_error(ScrapeError::Upstream("长".repeat(1_000_000)));
        assert_eq!(error.message().chars().count(), MAX_MESSAGE_CHARS);
    }
}
