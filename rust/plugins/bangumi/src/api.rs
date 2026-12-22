//! The Bangumi HTTP API layer - `backend/app/bangumi.py` (bangumi.py:79-178),
//! plus the JSON→`RawSubject` projection the golden pins.
//!
//! # Only two hosts, ever
//!
//! `specs/bangumi-javdb.md` Q7 records the fact this module must preserve: the
//! frozen Python requests **`api.bgm.tv`** and (`covers.py`, not this plugin)
//! **`lain.bgm.tv`**. It never requests `bgm.tv`. `bgm.tv` appears twice, both
//! times as string concatenation:
//!
//! * `bangumi.py:166` - the detail page URL is *synthesised* as
//!   `https://bgm.tv/subject/{id}` (that is what reaches `apply-fields.javdb-url`),
//! * `bangumi.py:116` - the search response's own `url` field is passed through
//!   verbatim, and the live API returns `http://bgm.tv/subject/{id}`.
//!
//! Both spellings reach the same `apply-fields` slot and the difference is real
//! (`https` for detail, plain `http` for search), so [`SEARCH_HOSTS`] is exactly
//! `api.bgm.tv` and the URL builders below never emit a `bgm.tv` request.
//!
//! # Cache keys
//!
//! `bangumi_search:type{label}:{query}` and `bangumi_detail:anime:{source_id}`,
//! both under `source = "bangumi"` (`bangumi.py:81,129`; golden
//! `constants.json.cache_keys`). The keys are built here, not by the host, because
//! the host's `cache-get`/`cache-put` contract is a plain string key.

use crate::pyjson::Json;
use plugin_support::html::clean_html;

/// The only host this plugin may request (`specs/bangumi-javdb.md` Q7).
pub const API_HOST: &str = "api.bgm.tv";
/// The API root; `BANGUMI_BASE` in `bangumi.py:8`.
pub const BANGUMI_BASE: &str = "https://api.bgm.tv";
/// Hosts the plugin declares in `permissions.net`. `lain.bgm.tv` is referenced by
/// the recorded responses (cover URLs) but never *requested* by the plugin -
/// artwork download belongs to `mod-artwork` (E11), so it is deliberately absent.
pub const SEARCH_HOSTS: &[&str] = &["api.bgm.tv"];

/// `User-Agent` sent on every request (`bangumi.py:20`; golden
/// `constants.json.headers.bangumi_user_agent`).
pub const USER_AGENT: &str = "MediaTree/1.5 (https://github.com/mediatree)";
/// `Accept` header (`bangumi.py:21`).
pub const ACCEPT: &str = "application/json";
/// `scraper_http_timeout` = 10 s (`constants.json.effective`).
pub const HTTP_TIMEOUT_MS: u32 = 10_000;
/// `bangumi_cache_hours` = 168 h, i.e. 604 800 s (`constants.json.effective`).
pub const CACHE_TTL_SECS: u32 = 604_800;

/// `_TYPE_LABELS` (`bangumi.py:12`), in the same order.
pub const TYPE_LABELS: &[(i64, &str)] = &[
    (1, "书籍"),
    (2, "动画"),
    (3, "音乐"),
    (4, "游戏"),
    (6, "剧集"),
];

/// The label for a Bangumi `type` number; `""` when unknown (`bangumi.py:106`).
#[must_use]
pub fn type_label(bangumi_type: i64) -> &'static str {
    TYPE_LABELS
        .iter()
        .find(|(code, _)| *code == bangumi_type)
        .map(|(_, label)| *label)
        .unwrap_or("")
}

/// `f"bangumi_search:type{label}:{query}"` (`bangumi.py:81`).
///
/// `bangumi_type` is the raw string the caller passed (`None` → `all`), *not* a
/// validated number: `bangumi.py:80` uses `type_label = bangumi_type if bangumi_type else "all"`,
/// so an unexpected value such as `"7"` produces `type7` rather than falling back.
#[must_use]
pub fn search_cache_key(query: &str, bangumi_type: Option<&str>) -> String {
    let label = match bangumi_type {
        Some(value) if !value.is_empty() => value,
        _ => "all",
    };
    format!("bangumi_search:type{label}:{query}")
}

/// `f"bangumi_detail:anime:{source_id}"` (`bangumi.py:129`).
#[must_use]
pub fn detail_cache_key(source_id: &str) -> String {
    format!("bangumi_detail:anime:{source_id}")
}

/// Percent-encode one path segment the way `httpx` does.
///
/// The recorded replay keys are canonicalised by `tools/golden/upstream_replay.py`,
/// which re-encodes the path with `safe="/:@!$&'()*+,;=~"`; reproducing that set
/// here is what makes a runtime URL equal to a recorded one. In particular the
/// CJK queries become uppercase `%XX` runs and a space becomes `%20` - **not** `+`,
/// which is the query-string spelling and would produce a different replay key.
#[must_use]
pub fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || "/:@!$&'()*+,;=~-._".contains(ch) {
            out.push(ch);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

/// `GET {base}/search/subject/{query}?responseGroup=large[&type=N]`
/// (`bangumi.py:90-93`).
///
/// The query parameters are appended in the order Python builds the dict:
/// `responseGroup` first, then `type`. The replay loader sorts parameters, so the
/// order is not load-bearing for the tests, but keeping it identical means a
/// network trace of the Rust plugin and of the frozen Python look the same.
#[must_use]
pub fn search_url(query: &str, bangumi_type: Option<&str>) -> String {
    let mut url = format!(
        "{BANGUMI_BASE}/search/subject/{}?responseGroup=large",
        encode_path_segment(query)
    );
    if let Some(value) = bangumi_type {
        url.push_str("&type=");
        url.push_str(&encode_path_segment(value));
    }
    url
}

/// `GET {base}/v0/subjects/{id}` (`bangumi.py:137`).
#[must_use]
pub fn detail_url(source_id: &str) -> String {
    format!(
        "{BANGUMI_BASE}/v0/subjects/{}",
        encode_path_segment(source_id)
    )
}

// --------------------------------------------------------------------------- //
// Projections
// --------------------------------------------------------------------------- //

/// One row of `search_bangumi`'s result list (`bangumi.py:103-117`).
///
/// Field names and order follow the Python dict so the golden — which records the
/// dict verbatim — can be compared without a translation table. `raw` is kept as a
/// [`Json`] because `apply-fields.scraper-raw` serialises it back byte for byte.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchRow {
    /// `"bangumi"` (constant).
    pub source: &'static str,
    /// `str(item["id"])`.
    pub source_id: String,
    /// `str(item.get("type", 0))` - a **string**, unlike the detail row's number
    /// projection, because that is what the Python code produces.
    pub media_type: String,
    /// `_TYPE_LABELS.get(type, "")`.
    pub type_label: &'static str,
    /// `name_cn or name or query`.
    pub title: String,
    /// `name or ""`.
    pub original_title: String,
    /// `_clean_html(summary)`.
    pub overview: String,
    /// `images.large or common or medium`.
    pub poster_url: Option<String>,
    /// `air_date`.
    pub release_date: Option<String>,
    /// `rating.score`, keeping the upstream **number shape**.
    ///
    /// The golden records the cached `json.dumps` text of this dict, and Python
    /// prints an integer payload as `9` while a float is `9.0`. Storing `f64` here
    /// would silently rewrite `"score": 9` as `9.0` and change every cache digest
    /// (`bangumi.api.json` catches it: subject 300258 has an integer score).
    pub score: Option<Json>,
    /// `rating.total`, same shape rule as [`Self::score`].
    pub votes: Option<Json>,
    /// `eps_count or eps` - `None` when both are absent **and** when they are both
    /// zero, because Python's `or` treats `0` as falsy. Shape preserved like
    /// [`Self::score`].
    pub eps: Option<Json>,
    /// `item["url"]` verbatim (the live API returns `http://bgm.tv/...`).
    pub bgm_url: Option<String>,
    /// The whole upstream item.
    pub raw: Json,
}

/// One detail record (`bangumi.py:151-171`).
#[derive(Debug, Clone, PartialEq)]
pub struct DetailRow {
    /// `"bangumi"`.
    pub source: &'static str,
    /// The requested id, echoed back (`bangumi.py:153` uses `source_id`, not
    /// `data["id"]`).
    pub source_id: String,
    /// `str(data.get("type", 0))`.
    pub media_type: String,
    /// `_TYPE_LABELS.get(type, "")`.
    pub type_label: &'static str,
    /// `name_cn or name` - may be `""` (see `specs` §3.2).
    pub title: String,
    /// `name or ""`.
    pub original_title: String,
    /// `_clean_html(summary)`.
    pub overview: String,
    /// `images.large or common or medium`.
    pub poster_url: Option<String>,
    /// `date`.
    pub release_date: Option<String>,
    /// `platform` (detail only).
    pub platform: Option<String>,
    /// `total_episodes or eps, 0` - note the trailing `0` default, which is why
    /// this field exists even when the upstream omits it.
    pub eps: i64,
    /// `rating.score`, number shape preserved ([`SearchRow::score`]).
    pub score: Option<Json>,
    /// `rating.total`, number shape preserved.
    pub votes: Option<Json>,
    /// `", ".join(tags[:10])` or `None`.
    pub genre: Option<String>,
    /// `https://bgm.tv/subject/{id}` - **synthesised**, never requested.
    pub bgm_url: String,
    /// `collection.collect`, default `0`.
    pub collection_total: i64,
    /// `_bangumi_staff_from_infobox(...).0`.
    pub cast: Vec<Staff>,
    /// `_bangumi_staff_from_infobox(...).1`.
    pub crew: Vec<Staff>,
    /// The whole upstream payload.
    pub raw: Json,
}

/// A `cast` / `crew` member (`bangumi.py:40-76`), with the Python dict's shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staff {
    /// Person name, already stripped.
    pub name: String,
    /// Always `""` for Bangumi cast members (`bangumi.py:73`) and absent for crew.
    pub role: Option<String>,
    /// The mapped job (`Director`, `Studio`, ...) - crew only.
    pub job: Option<String>,
    /// The original Chinese infobox key - crew only.
    pub department: Option<String>,
    /// Always `"bangumi"`.
    pub source: &'static str,
}

/// `bangumi._bangumi_staff_from_infobox` (`bangumi.py:40-76`).
///
/// The two key sets are spelled out here rather than derived, because their order
/// and contents are what `fixtures/golden/bangumi_javdb/bangumi.infobox.json`
/// records (12 corpora, including the non-list / non-dict / empty-name edges).
#[must_use]
pub fn staff_from_infobox(infobox: Option<&Json>) -> (Vec<Staff>, Vec<Staff>) {
    let mut cast = Vec::new();
    let mut crew = Vec::new();
    let Some(Json::Array(items)) = infobox else {
        // `if not isinstance(infobox, list): return [], []`
        return (cast, crew);
    };
    for item in items {
        let Json::Object(_) = item else {
            // `if not isinstance(item, dict): continue`
            continue;
        };
        let key = item.get("key").map(json_str_or_empty).unwrap_or_default();
        let value = item.get("value");
        // `values = val if isinstance(val, list) else [val]` - `None` included,
        // which then yields no names.
        let values: Vec<&Json> = match value {
            Some(Json::Array(list)) => list.iter().collect(),
            Some(other) => vec![other],
            None => Vec::new(),
        };
        let mut names: Vec<String> = Vec::new();
        for value in values {
            // `name = v.get("v") or v.get("name")` for dicts, else the value itself,
            // then `str(name or "").strip()`.
            let name = match value {
                Json::Object(_) => value
                    .get("v")
                    .filter(|candidate| !is_python_falsy(candidate))
                    .or_else(|| value.get("name"))
                    .map(json_str_or_empty)
                    .unwrap_or_default(),
                other => json_str_or_empty(other),
            };
            let name = name.trim().to_string();
            if !name.is_empty() {
                names.push(name);
            }
        }
        const CAST_KEYS: [&str; 4] = ["声优", "主演", "演员", "Cast"];
        if CAST_KEYS.contains(&key.as_str()) {
            cast.extend(names.into_iter().map(|name| Staff {
                name,
                role: Some(String::new()),
                job: None,
                department: None,
                source: "bangumi",
            }));
        } else if let Some(job) = crew_job(&key) {
            crew.extend(names.into_iter().map(|name| Staff {
                name,
                role: None,
                job: Some(job.to_string()),
                department: Some(key.clone()),
                source: "bangumi",
            }));
        }
    }
    (cast, crew)
}

impl SearchRow {
    /// `rating.score` as `f64` for the WIT `option<f64>` slot.
    #[must_use]
    pub fn score_f64(&self) -> Option<f64> {
        self.score.as_ref().and_then(Json::as_f64)
    }

    /// `rating.total` as `i64`.
    #[must_use]
    pub fn votes_i64(&self) -> Option<i64> {
        self.votes.as_ref().and_then(Json::as_i64)
    }

    /// `eps` as `i64`.
    #[must_use]
    pub fn eps_i64(&self) -> Option<i64> {
        self.eps.as_ref().and_then(Json::as_i64)
    }
}

impl DetailRow {
    /// `rating.score` as `f64` for `apply-fields.javdb-score`.
    #[must_use]
    pub fn score_f64(&self) -> Option<f64> {
        self.score.as_ref().and_then(Json::as_f64)
    }

    /// `rating.total` as `i64` for `apply-fields.javdb-likes`.
    #[must_use]
    pub fn votes_i64(&self) -> Option<i64> {
        self.votes.as_ref().and_then(Json::as_i64)
    }
}

/// `crew_map` (`bangumi.py:46-56`), value side.
#[must_use]
pub fn crew_job(department: &str) -> Option<&'static str> {
    Some(match department {
        "导演" => "Director",
        "监督" => "Supervisor",
        "系列导演" => "Series Director",
        "动画监督" => "Animation Director",
        "脚本" => "Writer",
        "编剧" => "Writer",
        "原作" => "Original Creator",
        "制作" => "Studio",
        "动画制作" => "Studio",
        _ => return None,
    })
}

/// `str(name or "")` - **not** `str(name)`.
///
/// `bangumi.py:68` is `name = str(name or "").strip()`, so Python's truthiness runs
/// *before* the string conversion: `None`, `False`, `0` and `""` all become the
/// empty string, while a truthy value keeps its `repr` (`42` → `"42"`, `True` →
/// `"True"`). Getting this backwards turns an infobox entry with
/// `"value": null` into a cast member literally named `"None"` - which is exactly
/// the golden case `value is None` in `bangumi.infobox.json`.
fn json_str_or_empty(value: &Json) -> String {
    if is_python_falsy(value) {
        return String::new();
    }
    match value {
        Json::String(text) => text.clone(),
        Json::Int(number) => number.to_string(),
        Json::Float(number) => {
            let mut out = String::new();
            crate::pyjson::write_float(&mut out, *number);
            out
        }
        Json::Bool(true) => "True".to_string(),
        Json::Bool(false) => String::new(),
        Json::Null => String::new(),
        Json::Array(_) | Json::Object(_) => String::new(),
    }
}

/// Python truthiness for the value shapes `bangumi.py:68` tests with `or`.
fn is_python_falsy(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::Bool(flag) => !*flag,
        Json::Int(number) => *number == 0,
        Json::Float(number) => *number == 0.0,
        Json::String(text) => text.is_empty(),
        Json::Array(items) => items.is_empty(),
        Json::Object(pairs) => pairs.is_empty(),
    }
}

/// `images.large or images.common or images.medium` (`bangumi.py:105,146`).
#[must_use]
pub fn poster_from_images(images: Option<&Json>) -> Option<String> {
    let images = images?;
    for key in ["large", "common", "medium"] {
        if let Some(value) = images.get(key) {
            if !is_python_falsy(value) {
                if let Some(text) = value.as_str() {
                    return Some(text.to_string());
                }
            }
        }
    }
    None
}

/// `", ".join(t["name"] for t in data["tags"][:10])` or `None` (`bangumi.py:148`).
#[must_use]
pub fn genre_from_tags(tags: Option<&Json>) -> Option<String> {
    let Json::Array(items) = tags? else {
        return None;
    };
    let names: Vec<String> = items
        .iter()
        .take(10)
        .map(|tag| tag.get("name").map(json_str_or_empty).unwrap_or_default())
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

/// `search_bangumi`'s per-item projection (`bangumi.py:103-117`).
///
/// `query` is only used as the title fallback, exactly as in Python
/// (`item.get("name_cn") or item.get("name", query)`): a *missing* `name` falls
/// back to the query, while an empty-string `name` also falls back because Python's
/// `or` chains on truthiness.
#[must_use]
pub fn project_search_row(item: &Json, query: &str) -> SearchRow {
    let id = item.get("id").and_then(Json::as_i64).unwrap_or(0);
    let bangumi_type = item
        .get("type")
        .map(|value| value.as_i64().unwrap_or(0))
        .unwrap_or(0);
    let title = {
        let name_cn = item.get("name_cn").and_then(Json::as_str).unwrap_or("");
        if !name_cn.is_empty() {
            name_cn.to_string()
        } else {
            let name = item.get("name").and_then(Json::as_str).unwrap_or("");
            if !name.is_empty() {
                name.to_string()
            } else {
                query.to_string()
            }
        }
    };
    let eps = {
        let eps_count = item
            .get("eps_count")
            .filter(|value| !is_python_falsy(value));
        let eps_field = item.get("eps").filter(|value| !is_python_falsy(value));
        eps_count
            .or(eps_field)
            .filter(|value| !is_python_falsy(value))
            .cloned()
    };
    SearchRow {
        source: "bangumi",
        source_id: id.to_string(),
        media_type: bangumi_type.to_string(),
        type_label: type_label(bangumi_type),
        title,
        original_title: item
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        overview: clean_html(item.get("summary").and_then(Json::as_str).unwrap_or("")),
        poster_url: poster_from_images(item.get("images")),
        release_date: item
            .get("air_date")
            .and_then(Json::as_str)
            .map(str::to_string),
        score: item
            .get("rating")
            .and_then(|rating| rating.get("score"))
            .filter(|value| !is_python_falsy(value))
            .cloned(),
        votes: item
            .get("rating")
            .and_then(|rating| rating.get("total"))
            .filter(|value| !is_python_falsy(value))
            .cloned(),
        eps,
        bgm_url: item.get("url").and_then(Json::as_str).map(str::to_string),
        raw: item.clone(),
    }
}

/// `fetch_bangumi_detail`'s projection (`bangumi.py:151-171`).
#[must_use]
pub fn project_detail_row(source_id: &str, data: &Json) -> DetailRow {
    let bangumi_type = data
        .get("type")
        .map(|value| value.as_i64().unwrap_or(0))
        .unwrap_or(0);
    let title = {
        let name_cn = data.get("name_cn").and_then(Json::as_str).unwrap_or("");
        if !name_cn.is_empty() {
            name_cn.to_string()
        } else {
            data.get("name")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_string()
        }
    };
    let eps = {
        let total = data
            .get("total_episodes")
            .filter(|value| !is_python_falsy(value));
        total
            .or_else(|| data.get("eps").filter(|value| !is_python_falsy(value)))
            .and_then(Json::as_i64)
            .unwrap_or(0)
    };
    let (cast, crew) = staff_from_infobox(data.get("infobox"));
    DetailRow {
        source: "bangumi",
        source_id: source_id.to_string(),
        media_type: bangumi_type.to_string(),
        type_label: type_label(bangumi_type),
        title,
        original_title: data
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        overview: clean_html(data.get("summary").and_then(Json::as_str).unwrap_or("")),
        poster_url: poster_from_images(data.get("images")),
        release_date: data.get("date").and_then(Json::as_str).map(str::to_string),
        platform: data
            .get("platform")
            .and_then(Json::as_str)
            .map(str::to_string),
        eps,
        score: data
            .get("rating")
            .and_then(|rating| rating.get("score"))
            .filter(|value| !is_python_falsy(value))
            .cloned(),
        votes: data
            .get("rating")
            .and_then(|rating| rating.get("total"))
            .filter(|value| !is_python_falsy(value))
            .cloned(),
        genre: genre_from_tags(data.get("tags")),
        // Synthesised, never requested: `bangumi.py:166` plus the fact recorded in
        // `specs/bangumi-javdb.md` Q7.
        bgm_url: format!("https://bgm.tv/subject/{source_id}"),
        collection_total: data
            .get("collection")
            .and_then(|collection| collection.get("collect"))
            .and_then(Json::as_i64)
            .unwrap_or(0),
        cast,
        crew,
        raw: data.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_urls_match_the_recorded_replay_keys() {
        // The replay keys of `fixtures/upstream/tape.jsonl`, verbatim.
        assert_eq!(
            search_url("攻壳机动队", None),
            "https://api.bgm.tv/search/subject/%E6%94%BB%E5%A3%B3%E6%9C%BA%E5%8A%A8%E9%98%9F?responseGroup=large"
        );
        assert_eq!(
            search_url("攻壳机动队", Some("2")),
            "https://api.bgm.tv/search/subject/%E6%94%BB%E5%A3%B3%E6%9C%BA%E5%8A%A8%E9%98%9F?responseGroup=large&type=2"
        );
        assert_eq!(
            search_url("zzzz no such anime zzzz", Some("6")),
            "https://api.bgm.tv/search/subject/zzzz%20no%20such%20anime%20zzzz?responseGroup=large&type=6"
        );
        assert_eq!(detail_url("8"), "https://api.bgm.tv/v0/subjects/8");
    }

    #[test]
    fn no_url_ever_targets_bgm_tv() {
        // Q7: `bgm.tv` is display-only. This is the invariant a reviewer should be
        // able to check by reading one test.
        for url in [
            search_url("攻壳机动队", None),
            search_url("x", Some("6")),
            detail_url("8"),
        ] {
            assert!(!url.contains("//bgm.tv"), "{url}");
        }
        assert_eq!(SEARCH_HOSTS, &["api.bgm.tv"]);
    }

    #[test]
    fn cache_keys_match_the_golden() {
        assert_eq!(
            search_cache_key("攻壳机动队", None),
            "bangumi_search:typeall:攻壳机动队"
        );
        assert_eq!(
            search_cache_key("攻壳机动队", Some("2")),
            "bangumi_search:type2:攻壳机动队"
        );
        // An unrecognised type string is passed through, not normalised.
        assert_eq!(search_cache_key("x", Some("7")), "bangumi_search:type7:x");
        assert_eq!(
            detail_cache_key("999999999"),
            "bangumi_detail:anime:999999999"
        );
    }

    #[test]
    fn type_labels_match_the_golden() {
        for (code, label) in [
            (1, "书籍"),
            (2, "动画"),
            (3, "音乐"),
            (4, "游戏"),
            (6, "剧集"),
        ] {
            assert_eq!(type_label(code), label);
        }
        assert_eq!(type_label(5), "");
        assert_eq!(type_label(0), "");
    }

    #[test]
    fn a_unknown_key_produces_no_staff() {
        let infobox = Json::Array(vec![Json::object([
            ("key", Json::String("中文名".into())),
            ("value", Json::String("x".into())),
        ])]);
        let (cast, crew) = staff_from_infobox(Some(&infobox));
        assert!(cast.is_empty());
        assert!(crew.is_empty());
    }

    #[test]
    fn animation_production_lands_in_crew_as_studio() {
        // D-02, the counter-intuitive mapping this card must preserve.
        let infobox = Json::Array(vec![Json::object([
            ("key", Json::String("动画制作".into())),
            ("value", Json::String("サンライズ".into())),
        ])]);
        let (cast, crew) = staff_from_infobox(Some(&infobox));
        assert!(cast.is_empty());
        assert_eq!(crew.len(), 1);
        assert_eq!(crew[0].name, "サンライズ");
        assert_eq!(crew[0].job.as_deref(), Some("Studio"));
        assert_eq!(crew[0].department.as_deref(), Some("动画制作"));
    }
}
