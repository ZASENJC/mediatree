//! The `mediatree:scraper@1` surface of this plugin (`03-contracts.md` §8):
//! `search` / `detail` / `resolve` / `episodes` / `extras`.
//!
//! # Shape of this module
//!
//! Everything here is a **pure function of the host capabilities**. The plugin
//! never performs I/O itself: it asks a [`Host`] for `http-fetch`, `cache-*`,
//! `log`, `config-get` and `now-unix`, exactly as the WIT world declares. That
//! makes the whole scraping behaviour testable against the A7 tape with a fake
//! host, which is what `tests/` does.
//!
//! # The three-stage within-source fallback (the reason this card exists)
//!
//! `bangumi_scraper.full_scrape` (`bangumi_scraper.py:46-209`) tries, in order:
//!
//! 1. the multi-query loop over `build_search_queries(clean_title, [raw_title, code])`
//!    (`:73-112`), with the "relaxed accept" rule
//!    `not matched and query == primary_query and len(results) <= 2 and _is_specific_search_query(query)`;
//! 2. the same loop again with `bangumi_type="6"` (live-action TV) (`:114-149`);
//! 3. an **alias** re-search built from the `original_title`s collected in stage 1,
//!    de-duplicated, capped at 5 collected / 3 used, excluding queries already tried
//!    (`:151-197`); its relaxed-accept anchor is `alias_queries[0]` rather than
//!    `primary_query`.
//!
//! Cross-source fallback (`tmdb_tv_search` / `tmdb_movie_search`) is **not** here:
//! it is metadata orchestration (`scanner.build_fallback_chain`, B3a / E10).
//!
//! # `episodes` and `extras`
//!
//! Bangumi has no episode list and no passthrough surface:
//!
//! * `episodes` returns an empty list. The frozen Python never extracts per-episode
//!   data from Bangumi - `match_episodes_in_folder` is TMDB-only
//!   (`specs/bangumi-javdb.md` §0-Q4: `episode-title` / `episode-still` are empty for
//!   both sources).
//! * `extras` rejects every `kind` with `invalid-input`, because there is no Bangumi
//!   route behind any of the ten TMDB passthrough kinds (`specs/tmdb.md` §2.2).
//!   Returning `""` would silently look like "upstream returned nothing", which the
//!   gateway turns into an empty payload instead of an error.

use crate::api::{
    detail_cache_key, detail_url, project_detail_row, project_search_row, search_cache_key,
    search_url, DetailRow, SearchRow, ACCEPT, CACHE_TTL_SECS, HTTP_TIMEOUT_MS, USER_AGENT,
};
use crate::convert::{apply_fields_from_detail, ApplyFields};
use crate::json;
use crate::pyjson::Json;
use mt_naming::{
    build_search_queries, candidate_title_matches, clean_search_title, is_specific_search_query,
};

/// Levels of [`Host::log`], matching Python's `logger.info` and `logger.warning`.
const INFO: u8 = 2;
const WARN: u8 = 3;

/// `scraper_api_concurrency` is not modelled: the host owns connection limits, and
/// WIT `http-fetch` is a blocking call from the plugin's point of view.
///
/// `bangumi.py:99` truncates the upstream list to five **before** the caller's
/// `limit` is applied (`bangumi_scraper.py:25` does `rows[:limit]`).
pub const SEARCH_RESULT_CAP: usize = 5;
/// `bangumi_scraper.py:86,128,180` - only the first three candidates are matched.
pub const MATCH_WINDOW: usize = 3;
/// `bangumi_scraper.py:157` - aliases are collected from at most this many names.
pub const ALIAS_COLLECT_CAP: usize = 5;
/// `bangumi_scraper.py:165` - at most this many alias queries are tried.
pub const ALIAS_QUERY_CAP: usize = 3;
/// The `type=6` fallback's query parameter (`bangumi_scraper.py:129`).
pub const LIVE_ACTION_TYPE: &str = "6";

// --------------------------------------------------------------------------- //
// WIT-shaped records
// --------------------------------------------------------------------------- //

/// `scrape-context` (`03-contracts.md` §8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrapeContext {
    /// `scraper-name`, e.g. `"bangumi"`.
    pub scraper_name: String,
    /// `bypass-cache` - when true, `cache-get` is skipped but `cache-put` still runs
    /// (`03-contracts.md` §8: "bypass-cache = true only skips reads").
    pub bypass_cache: bool,
    /// `library-root` (unused by this source, kept for the record's shape).
    pub library_root: String,
    /// `media-type-hint` (ignored, like the frozen Python: `bangumi_scraper.py:423`).
    pub media_type_hint: Option<String>,
}

/// `types.candidate` (`03-contracts.md` §8).
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// `"bangumi"`.
    pub source: String,
    /// The Bangumi subject id as a string.
    pub source_id: String,
    /// `name_cn or name or query`.
    pub title: String,
    /// `name`.
    pub original_title: Option<String>,
    /// `parse_year(release_date)`.
    pub year: Option<i32>,
    /// `"tv"` - hard-coded by `bangumi_scraper.py:223` even for type=1 books.
    pub media_type: Option<String>,
    /// `poster_url`.
    pub poster_url: Option<String>,
    /// `backdrop_url` - always `None` for Bangumi.
    pub backdrop_url: Option<String>,
    /// `overview or None`.
    pub overview: Option<String>,
    /// `rating.score`.
    pub score: Option<f64>,
    /// `raw` re-serialised with `py_json_dumps`.
    pub raw_json: Option<String>,
}

/// `types.resolved` (`03-contracts.md` §8).
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    /// The `apply-fields` record.
    pub fields: ApplyFields,
    /// `_exact_match` - **false** for Bangumi (`utils.py` call sites pass
    /// `exact=False`, `bangumi_scraper.py:207`).
    pub exact_match: bool,
    /// `_search_match_passed` - **true** for Bangumi (`bangumi_scraper.py:208`).
    pub search_match_passed: bool,
}

/// `types.episode` (`03-contracts.md` §8). Bangumi never produces one.
#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    /// Season number.
    pub season: i32,
    /// Episode number.
    pub episode: i32,
    /// Episode title.
    pub title: Option<String>,
    /// Episode overview.
    pub overview: Option<String>,
    /// Episode still URL.
    pub still_url: Option<String>,
    /// Episode cast.
    pub cast: Vec<crate::api::Staff>,
    /// Episode crew.
    pub crew: Vec<crate::api::Staff>,
}

/// `resolve-mode` (`03-contracts.md` §8).
///
/// Bangumi has a single resolve behaviour, so the mode is carried for interface
/// fidelity and never branches on (`bangumi_scraper.py:46-209` has no mode parameter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    /// Full scrape: search + match + detail.
    Full,
    /// Title search: the same work, requested by the orchestrator when only a title is
    /// known. Identical for Bangumi.
    TitleSearch,
}

/// `types.resolve-input` (`03-contracts.md` §8).
///
/// `clean_title` and `movie_json` are accepted and ignored: the frozen Python
/// recomputes the clean title (`bangumi_scraper.py:62`) and never reads the movie
/// record, and `movie` is only used by Javdatabase's explicit-code gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveInput {
    /// Which resolve variant the orchestrator asked for.
    pub mode: ResolveMode,
    /// The folder/search name.
    pub search_name: String,
    /// The orchestrator's cleaning of `search_name` (recomputed by the plugin).
    pub clean_title: Option<String>,
    /// The extracted local code (`""` when none).
    pub code: String,
    /// Extra names the scan recorded for this folder.
    pub candidate_names: Vec<String>,
    /// The movie row as JSON, if the orchestrator has one.
    pub movie_json: Option<String>,
}

/// `scrape-error` (`03-contracts.md` §8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrapeError {
    /// Upstream has no such subject; the Python equivalent is `None`, which the
    /// orchestrator treats as "this source did not match".
    NotFound,
    /// Upstream asked us to slow down.
    RateLimited(u32),
    /// Credentials missing or rejected. Bangumi needs none, so this is only
    /// produced when the host reports 401/403.
    Unauthorized,
    /// Transport or upstream failure, with a short message for the log.
    Upstream(String),
    /// The caller passed something the interface cannot express.
    InvalidInput(String),
}

impl std::fmt::Display for ScrapeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScrapeError::NotFound => write!(formatter, "not-found"),
            ScrapeError::RateLimited(seconds) => write!(formatter, "rate-limited({seconds})"),
            ScrapeError::Unauthorized => write!(formatter, "unauthorized"),
            ScrapeError::Upstream(message) => write!(formatter, "upstream: {message}"),
            ScrapeError::InvalidInput(message) => write!(formatter, "invalid-input: {message}"),
        }
    }
}

// --------------------------------------------------------------------------- //
// Host capabilities
// --------------------------------------------------------------------------- //

/// One `http-fetch` request (`host.http-request`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// Method, always `GET` here.
    pub method: String,
    /// Absolute URL.
    pub url: String,
    /// Header pairs.
    pub headers: Vec<(String, String)>,
    /// Optional body.
    pub body: Option<Vec<u8>>,
    /// Timeout in milliseconds.
    pub timeout_ms: u32,
}

/// One `http-fetch` response (`host.http-response`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Header pairs.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The body decoded as UTF-8. Bangumi serves `application/json` with a UTF-8
    /// declaration and `httpx.resp.json()` decodes the same way, so invalid bytes
    /// become U+FFFD rather than an error.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// The `host` interface from `mediatree:scraper@1`.
///
/// Implemented by the plugin-runner for real, and by a tape-backed fake in tests.
/// Every method mirrors one WIT import, so a fake host is enough to exercise the
/// plugin end to end.
pub trait Host {
    /// `http-fetch`. The host enforces the manifest's `permissions.net` allowlist,
    /// redirect re-checks, the 8 MiB body cap and `net.min_interval_ms`.
    fn http_fetch(&mut self, request: HttpRequest) -> Result<HttpResponse, String>;
    /// `cache-get`; `None` on a miss **or** when the caller asked to bypass reads.
    fn cache_get(&mut self, key: &str) -> Option<String>;
    /// `cache-put` with the manifest's `cache.max_ttl_secs` as the ceiling.
    fn cache_put(&mut self, key: &str, value: &str, ttl_secs: u32);
    /// `log(level, message)`; level 0 = trace .. 4 = error.
    fn log(&mut self, level: u8, message: &str);
    /// `config-get`; only manifest-declared keys are readable.
    fn config_get(&mut self, key: &str) -> Option<String>;
    /// `now-unix`.
    fn now_unix(&mut self) -> u64;
}

// --------------------------------------------------------------------------- //
// The scraper
// --------------------------------------------------------------------------- //

/// The Bangumi scraper. Stateless apart from the host handle it is given per call,
/// so a runner can reuse one value for every request.
#[derive(Debug, Clone, Copy, Default)]
pub struct BangumiScraper;

impl BangumiScraper {
    /// `search` - `bangumi_scraper.py:14-28` over `bangumi.py:79-125`.
    ///
    /// `media_type` is accepted and ignored (`bangumi_scraper.py:20` has no branch on
    /// it); `limit` truncates the already-5-capped list, so `limit > 5` has no
    /// additional effect.
    ///
    /// # Errors
    ///
    /// Transport failures surface as [`ScrapeError::Upstream`]. An upstream 4xx/5xx
    /// does **not**: `bangumi.py:97-122` logs a warning and returns `[]`, so the
    /// caller sees "no results" rather than an error. That asymmetry is deliberate
    /// and observable (`bangumi.detail.999999999` for the detail path, which returns
    /// `None`).
    pub fn search(
        &self,
        host: &mut impl Host,
        ctx: &ScrapeContext,
        query: &str,
        _media_type: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Candidate>, ScrapeError> {
        let rows = self.search_rows(host, ctx, query, None)?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(rows
            .iter()
            .take(limit)
            .map(|row| self.candidate_from_row(row))
            .collect())
    }

    /// `detail` - `bangumi_scraper.py:30-44` over `bangumi.py:128-178`.
    ///
    /// `media_type` is ignored (`normalize_result` hard-codes `"tv"`).
    ///
    /// # Errors
    ///
    /// Only transport problems. A missing subject returns `Ok(None)`, matching
    /// `fetch_bangumi_detail`'s `None` for 404 (`bangumi.py:174-175`, golden
    /// `bangumi.detail.999999999`).
    pub fn detail(
        &self,
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
        _media_type: Option<&str>,
    ) -> Result<Option<ApplyFields>, ScrapeError> {
        Ok(self
            .fetch_detail(host, ctx, source_id)?
            .map(|row| apply_fields_from_detail(&row)))
    }

    /// `resolve` - the three-stage within-source fallback
    /// (`bangumi_scraper.py:46-209`).
    ///
    /// `input.candidate_names` is not used, as in Python (`full_scrape` accepts and drops it).
    /// `input.clean_title` is ignored on purpose: the frozen Python **recomputes**
    /// it with `clean_search_title(search_name, [code])` (`:62`) and never reads the
    /// orchestrator's copy, so using the caller's value would silently change which
    /// queries run.
    ///
    /// # Errors
    ///
    /// Transport problems only; "no match" is `Ok(None)`.
    pub fn resolve(
        &self,
        host: &mut impl Host,
        ctx: &ScrapeContext,
        search_name: &str,
        code: &str,
    ) -> Result<Option<Resolved>, ScrapeError> {
        resolve_with(host, ctx, search_name, code)
    }

    /// `episodes` - always empty; Bangumi has no episode data
    /// (`specs/bangumi-javdb.md` §0-Q4).
    ///
    /// # Errors
    ///
    /// Never.
    pub fn episodes(
        &self,
        _host: &mut impl Host,
        _ctx: &ScrapeContext,
        _source_id: &str,
        _season: i32,
    ) -> Result<Vec<Episode>, ScrapeError> {
        Ok(Vec::new())
    }

    /// `extras` - every kind is `invalid-input`; there is no Bangumi passthrough.
    ///
    /// # Errors
    ///
    /// Always, with the offending `kind` echoed back so the gateway's log names it.
    pub fn extras(
        &self,
        _host: &mut impl Host,
        _ctx: &ScrapeContext,
        kind: &str,
        _args_json: &str,
    ) -> Result<String, ScrapeError> {
        Err(ScrapeError::InvalidInput(format!(
            "bangumi has no extras capability; kind={kind:?}"
        )))
    }

    // ----------------------------------------------------------------------- //
    // Internals
    // ----------------------------------------------------------------------- //

    /// `search_bangumi` with an explicit `bangumi_type`, exposed for the tests that
    /// pin `bangumi.api.json`'s `type=2` scenario. The WIT `search` has no such
    /// parameter (specs §8, hint 3), and `resolve` stage 2 is the only production
    /// caller - it passes `"6"`.
    ///
    /// # Errors
    ///
    /// Transport failures, as [`Self::search_rows`].
    pub fn search_rows_with_type(
        &self,
        host: &mut impl Host,
        ctx: &ScrapeContext,
        query: &str,
        bangumi_type: Option<&str>,
    ) -> Result<Vec<SearchRow>, ScrapeError> {
        self.search_rows(host, ctx, query, bangumi_type)
    }

    /// `search_bangumi` (`bangumi.py:79-125`), cache included.
    ///
    /// Public because it is the layer the goldens pin directly
    /// (`bangumi.api.json` records the Python dict, which is `SearchRow`), while
    /// `search` folds it into the WIT `candidate` list.
    pub fn search_rows(
        &self,
        host: &mut impl Host,
        ctx: &ScrapeContext,
        query: &str,
        bangumi_type: Option<&str>,
    ) -> Result<Vec<SearchRow>, ScrapeError> {
        let key = search_cache_key(query, bangumi_type);
        if let Some(Json::Array(items)) = read_cache(host, ctx, &key) {
            host.log(INFO, &format!("Bangumi cache hit: {key}"));
            return Ok(items.iter().map(row_from_cache).collect());
        }

        let url = search_url(query, bangumi_type);
        host.log(
            INFO,
            &format!(
                "Bangumi search endpoint: /search/subject query='{query}' type={}",
                bangumi_type.unwrap_or("all")
            ),
        );
        let rows = match http_get_json(host, &url) {
            Ok(Some(data)) => {
                let mut rows = Vec::new();
                if let Json::Array(items) = &data {
                    let _ = items;
                }
                let list = data.get("list").and_then(Json::as_array).unwrap_or(&[]);
                for item in list.iter().take(SEARCH_RESULT_CAP) {
                    rows.push(project_search_row(item, query));
                }
                rows
            }
            Ok(None) => {
                // Non-2xx: `raise_for_status()` raises, the handler logs and the
                // function falls through to the cache write with the empty list.
                host.log(
                    WARN,
                    &format!("Bangumi search HTTP error for '{query}': non-2xx status"),
                );
                Vec::new()
            }
            Err(message) => {
                // `except Exception` around the whole body: transport and JSON
                // failures both degrade to an empty list (`bangumi.py:121-122`).
                host.log(
                    WARN,
                    &format!("Bangumi search error for '{query}': {message}"),
                );
                Vec::new()
            }
        };

        // `set_scraper_cache` runs unconditionally, and an empty payload deletes the
        // row (`database.py:1432-1435`). Writing through the host's `cache-put` with
        // an empty array is how that DELETE is expressed across the WIT boundary
        // (`03-contracts.md` §8: "empty results are cached as a DELETE").
        write_cache(host, &key, &rows_to_cache_json(&rows));
        Ok(rows)
    }

    /// `fetch_bangumi_detail` (`bangumi.py:128-178`), cache included.
    ///
    /// Public for the same reason as [`Self::search_rows`]: `bangumi.api.json`
    /// records this dict.
    pub fn fetch_detail(
        &self,
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
    ) -> Result<Option<DetailRow>, ScrapeError> {
        let key = detail_cache_key(source_id);
        if let Some(cached) = read_cache(host, ctx, &key) {
            host.log(INFO, &format!("Bangumi cache hit: {key}"));
            return Ok(Some(detail_from_cache(&cached, source_id)));
        }

        let url = detail_url(source_id);
        host.log(
            INFO,
            &format!("Bangumi detail endpoint: /v0/subjects/{source_id}"),
        );
        match http_get_json(host, &url) {
            Ok(Some(data)) => {
                let row = project_detail_row(source_id, &data);
                // Cached only on success: `bangumi.py:172-173` is inside the `try`,
                // and both `except` branches return before reaching it.
                write_cache(host, &key, &detail_to_cache_json(&row));
                Ok(Some(row))
            }
            Ok(None) => {
                host.log(
                    WARN,
                    &format!("Bangumi detail HTTP error for {source_id}: non-2xx status"),
                );
                Ok(None)
            }
            Err(message) => {
                host.log(
                    WARN,
                    &format!("Bangumi detail error for {source_id}: {message}"),
                );
                Ok(None)
            }
        }
    }

    /// `bangumi_scraper._candidate_from_dict` (`:236-249`).
    fn candidate_from_row(&self, row: &SearchRow) -> Candidate {
        Candidate {
            source: row.source.to_string(),
            source_id: row.source_id.clone(),
            title: row.title.clone(),
            original_title: opt_string(&row.original_title),
            year: crate::convert::parse_year(row.release_date.as_deref()),
            // Hard-coded `"tv"` (`bangumi_scraper.py:241`).
            media_type: Some("tv".to_string()),
            poster_url: row.poster_url.clone(),
            backdrop_url: None,
            overview: opt_string(&row.overview),
            score: row.score_f64(),
            // `_candidate_from_dict` sets `raw=raw` where `raw` is the
            // `search_bangumi` dict, so the candidate's `raw-json` is that dict -
            // not the upstream item nested inside it. The golden's `raw_sha256` is
            // `_sha256_json(c.raw or {})` for exactly this value.
            raw_json: Some(crate::pyjson::py_json_dumps(&row_to_cache_json(row))),
        }
    }
}

/// `""` → `None` (the `_opt` rule).
fn opt_string(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// The three-stage fallback, factored out so tests can drive it directly.
fn resolve_with(
    host: &mut impl Host,
    ctx: &ScrapeContext,
    search_name: &str,
    code: &str,
) -> Result<Option<Resolved>, ScrapeError> {
    let scraper = BangumiScraper;
    let raw_title = search_name;
    // `clean_search_title(search_name, [code])` (`bangumi_scraper.py:62`).
    let clean_title = clean_search_title(&[raw_title, code]);
    if clean_title.is_empty() {
        // `:63-65` - not a single request is made.
        host.log(
            INFO,
            &format!("  Bangumi: no clean title for raw_title='{raw_title}', skipping search"),
        );
        return Ok(None);
    }

    let mut names = vec![clean_title.as_str(), raw_title, code];
    let queries = build_search_queries(&names);
    let primary_query = queries
        .first()
        .cloned()
        .unwrap_or_else(|| clean_title.clone());
    let mut seen_original_titles: Vec<String> = Vec::new();
    let mut best: Option<SearchRow> = None;
    let mut _failures: Vec<String> = Vec::new();

    // ---- stage 1: multi-query loop (bangumi_scraper.py:73-112) ------------
    for query in &queries {
        if query.is_empty() {
            continue;
        }
        host.log(
            INFO,
            &format!(
                "  fallback step=bangumi_search raw_title='{raw_title}' clean_title='{clean_title}' query='{query}'"
            ),
        );
        let results = scraper.search_rows(host, ctx, query, None)?;
        host.log(
            INFO,
            &format!(
                "  bangumi_search: candidates={} query='{query}'",
                results.len()
            ),
        );
        if results.is_empty() {
            continue;
        }
        for candidate in results.iter().take(MATCH_WINDOW) {
            if !candidate.original_title.is_empty()
                && !seen_original_titles.contains(&candidate.original_title)
            {
                seen_original_titles.push(candidate.original_title.clone());
            }
            let matched = candidate_matches(candidate, &clean_title, query, code)
                || relaxed_accept(query, &primary_query, results.len(), query);
            if matched {
                best = Some(candidate.clone());
                break;
            }
        }
        if best.is_some() {
            break;
        }
    }

    // ---- stage 2: type=6 (bangumi_scraper.py:114-149) ---------------------
    if best.is_none() {
        host.log(
            INFO,
            &format!(
                "  Bangumi: anime/all search no match for '{clean_title}', trying live-action type=6"
            ),
        );
        for query in &queries {
            if query.is_empty() {
                continue;
            }
            let results = scraper.search_rows(host, ctx, query, Some(LIVE_ACTION_TYPE))?;
            host.log(
                INFO,
                &format!(
                    "  bangumi_search type=6: candidates={} query='{query}'",
                    results.len()
                ),
            );
            if results.is_empty() {
                continue;
            }
            for candidate in results.iter().take(MATCH_WINDOW) {
                let matched = candidate_matches(candidate, &clean_title, query, code)
                    || relaxed_accept(query, &primary_query, results.len(), query);
                if matched {
                    best = Some(candidate.clone());
                    break;
                }
            }
            if best.is_some() {
                break;
            }
        }
    }

    // ---- stage 3: alias fallback (bangumi_scraper.py:151-197) ------------
    if best.is_none() {
        let existing: Vec<String> = queries.iter().map(|query| query.to_lowercase()).collect();
        let aliases: Vec<String> = seen_original_titles
            .iter()
            .filter(|title| !title.trim().is_empty())
            .filter(|title| !existing.contains(&title.trim().to_lowercase()))
            .take(ALIAS_COLLECT_CAP)
            .cloned()
            .collect();
        if !aliases.is_empty() {
            host.log(
                INFO,
                &format!(
                    "  Bangumi: all searches failed, trying alias fallback with aliases={:?}",
                    &aliases[..aliases.len().min(ALIAS_QUERY_CAP)]
                ),
            );
            names.extend(aliases.iter().map(String::as_str));
            let alias_queries = build_search_queries(&names);
            let new_alias_queries: Vec<String> = alias_queries
                .iter()
                .filter(|query| !existing.contains(&query.to_lowercase()))
                .cloned()
                .collect();
            let anchor = alias_queries.first().cloned().unwrap_or_default();
            for query in new_alias_queries.iter().take(ALIAS_QUERY_CAP) {
                if query.is_empty() {
                    continue;
                }
                host.log(
                    INFO,
                    &format!(
                        "  fallback step=bangumi_search_alias clean_title='{clean_title}' query='{query}'"
                    ),
                );
                let results = scraper.search_rows(host, ctx, query, None)?;
                host.log(
                    INFO,
                    &format!(
                        "  bangumi_search alias: candidates={} query='{query}'",
                        results.len()
                    ),
                );
                if results.is_empty() {
                    continue;
                }
                for candidate in results.iter().take(MATCH_WINDOW) {
                    let matched = candidate_matches(candidate, &clean_title, query, code)
                        || relaxed_accept(query, &anchor, results.len(), query);
                    if matched {
                        best = Some(candidate.clone());
                        break;
                    }
                }
                if best.is_some() {
                    break;
                }
            }
        }
    }

    let Some(best) = best else {
        host.log(
            INFO,
            &format!("  Bangumi: no match for clean_title='{clean_title}'"),
        );
        return Ok(None);
    };

    // ---- detail + projection (bangumi_scraper.py:203-209) ----------------
    let Some(detail) = scraper.fetch_detail(host, ctx, &best.source_id)? else {
        return Ok(None);
    };
    if detail.title.is_empty() {
        // `:204-205` - a successful fetch with an empty title is treated as a miss.
        return Ok(None);
    }
    Ok(Some(Resolved {
        fields: apply_fields_from_detail(&detail),
        // `scrape_result_to_legacy(result, exact=False)` (`:207`).
        exact_match: false,
        // `data["_search_match_passed"] = True` (`:208`).
        search_match_passed: true,
    }))
}

/// `candidate_title_matches(candidate, clean_title, query, code)`.
fn candidate_matches(candidate: &SearchRow, clean_title: &str, query: &str, code: &str) -> bool {
    candidate_title_matches(
        &candidate.title,
        opt_string(&candidate.original_title).as_deref(),
        clean_title,
        query,
        if code.is_empty() { None } else { Some(code) },
    )
}

/// The "relaxed accept" rule shared by all three stages
/// (`bangumi_scraper.py:88-95, 137-143, 184-190`).
///
/// Note the third conjunct is `_is_specific_search_query(query)` in every stage, and
/// the first conjunct is `query == anchor` where the anchor is `primary_query` in
/// stages 1-2 and `alias_queries[0]` in stage 3. `candidate_count` is
/// `len(results)` (the full list, before truncation to three).
fn relaxed_accept(query: &str, anchor: &str, candidate_count: usize, specific: &str) -> bool {
    query == anchor && candidate_count <= 2 && is_specific_search_query(specific)
}

// --------------------------------------------------------------------------- //
// Cache plumbing
// --------------------------------------------------------------------------- //

/// Reads through the host, honouring `ctx.bypass_cache` **before** touching the
/// cache (`03-contracts.md` §8: bypass skips reads only).
fn read_cache(host: &mut impl Host, ctx: &ScrapeContext, key: &str) -> Option<Json> {
    if ctx.bypass_cache {
        return None;
    }
    let text = host.cache_get(key)?;
    match json::parse(&text) {
        Ok(value) => {
            // `_is_empty_scraper_cache_payload` deletes `None` / `{}` / `[]` and
            // reports a miss. `""`, `0` and `false` are *not* empty.
            if is_empty_payload(&value) {
                None
            } else {
                Some(value)
            }
        }
        // `except (json.JSONDecodeError, TypeError): return None` - a corrupt row is
        // a miss and is deliberately **not** deleted (`javdb.py:68-71` sibling).
        Err(_) => None,
    }
}

/// `03-contracts.md` §8: `None` / `{}` / `[]` delete; `""`, `0`, `false` do not.
fn is_empty_payload(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::Array(items) => items.is_empty(),
        Json::Object(pairs) => pairs.is_empty(),
        Json::Bool(_) | Json::Int(_) | Json::Float(_) | Json::String(_) => false,
    }
}

/// Writes through the host. An empty payload is written as `[]`, which the host's
/// `cache-put` turns into a DELETE (`03-contracts.md` §8).
fn write_cache(host: &mut impl Host, key: &str, value: &Json) {
    host.cache_put(key, &crate::pyjson::py_json_dumps(value), CACHE_TTL_SECS);
}

/// The cache stores the Python dicts, not the projected structs, because
/// `scraper_raw` is derived from the *raw* payload. Re-building the row from the
/// cached dict is what keeps a cache hit byte-identical to a cold fetch: the
/// recorded `data_sha256` in `bangumi.api.json` is over exactly this JSON.
fn rows_to_cache_json(rows: &[SearchRow]) -> Json {
    Json::Array(rows.iter().map(row_to_cache_json).collect())
}

/// The `search_bangumi` dict for one row - the value the plugin caches and the value
/// that becomes `apply-fields.scraper-raw` on the candidate path.
#[must_use]
pub fn search_row_cache_json(row: &SearchRow) -> Json {
    row_to_cache_json(row)
}

/// The `fetch_bangumi_detail` dict - cached and used as `apply-fields.scraper-raw`.
#[must_use]
pub fn detail_cache_json(row: &DetailRow) -> Json {
    detail_to_cache_json(row)
}

fn row_to_cache_json(row: &SearchRow) -> Json {
    Json::object([
        ("source", Json::String(row.source.to_string())),
        ("source_id", Json::String(row.source_id.clone())),
        ("media_type", Json::String(row.media_type.clone())),
        ("type_label", Json::String(row.type_label.to_string())),
        ("title", Json::String(row.title.clone())),
        ("original_title", Json::String(row.original_title.clone())),
        ("overview", Json::String(row.overview.clone())),
        ("poster_url", opt_json(row.poster_url.as_deref())),
        ("release_date", opt_json(row.release_date.as_deref())),
        // Cloned verbatim: the cached text is compared byte for byte, so the
        // number's shape (`9` vs `9.0`) must survive the round trip.
        ("score", row.score.clone().unwrap_or(Json::Null)),
        ("votes", row.votes.clone().unwrap_or(Json::Null)),
        ("eps", row.eps.clone().unwrap_or(Json::Null)),
        ("bgm_url", opt_json(row.bgm_url.as_deref())),
        ("raw", row.raw.clone()),
    ])
}

fn detail_to_cache_json(row: &DetailRow) -> Json {
    Json::object([
        ("source", Json::String(row.source.to_string())),
        ("source_id", Json::String(row.source_id.clone())),
        ("media_type", Json::String(row.media_type.clone())),
        ("type_label", Json::String(row.type_label.to_string())),
        ("title", Json::String(row.title.clone())),
        ("original_title", Json::String(row.original_title.clone())),
        ("overview", Json::String(row.overview.clone())),
        ("poster_url", opt_json(row.poster_url.as_deref())),
        ("release_date", opt_json(row.release_date.as_deref())),
        ("platform", opt_json(row.platform.as_deref())),
        ("eps", Json::Int(row.eps)),
        ("score", row.score.clone().unwrap_or(Json::Null)),
        ("votes", row.votes.clone().unwrap_or(Json::Null)),
        ("genre", opt_json(row.genre.as_deref())),
        ("bgm_url", Json::String(row.bgm_url.clone())),
        ("collection_total", Json::Int(row.collection_total)),
        ("cast", staff_to_json(&row.cast)),
        ("crew", staff_to_json(&row.crew)),
        ("raw", row.raw.clone()),
    ])
}

/// The Python staff dicts verbatim: `_bangumi_staff_from_infobox` builds **two
/// different shapes** - cast members are `{"name", "role", "source"}` and crew
/// members are `{"name", "job", "department", "source"}` (`bangumi.py:73,75`).
/// Emitting a superset with `null`s would change the cached bytes and therefore
/// the `data_sha256` the golden records.
fn staff_to_json(list: &[crate::api::Staff]) -> Json {
    Json::Array(
        list.iter()
            .map(|member| {
                if let Some(job) = &member.job {
                    Json::object([
                        ("name", Json::String(member.name.clone())),
                        ("job", Json::String(job.clone())),
                        (
                            "department",
                            Json::String(member.department.clone().unwrap_or_default()),
                        ),
                        ("source", Json::String(member.source.to_string())),
                    ])
                } else {
                    Json::object([
                        ("name", Json::String(member.name.clone())),
                        (
                            "role",
                            Json::String(member.role.clone().unwrap_or_default()),
                        ),
                        ("source", Json::String(member.source.to_string())),
                    ])
                }
            })
            .collect(),
    )
}

fn opt_json(value: Option<&str>) -> Json {
    match value {
        Some(text) => Json::String(text.to_string()),
        None => Json::Null,
    }
}

/// Rebuilds a [`SearchRow`] from its cached JSON.
///
/// The cache stores exactly what `search_bangumi` returns, so this is the inverse of
/// [`row_to_cache_json`]; a field the row does not have is not reconstructible and is
/// deliberately dropped rather than guessed.
fn row_from_cache(value: &Json) -> SearchRow {
    SearchRow {
        source: "bangumi",
        source_id: value
            .get("source_id")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        media_type: value
            .get("media_type")
            .and_then(Json::as_str)
            .unwrap_or("0")
            .to_string(),
        // The label is derived, so it is recomputed from the numeric type instead of
        // being trusted from the payload; both are identical for the recorded rows.
        type_label: crate::api::type_label(
            value
                .get("media_type")
                .and_then(Json::as_str)
                .and_then(|text| text.parse().ok())
                .unwrap_or(0),
        ),
        title: value
            .get("title")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        original_title: value
            .get("original_title")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        overview: value
            .get("overview")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        poster_url: value
            .get("poster_url")
            .and_then(Json::as_str)
            .map(str::to_string),
        release_date: value
            .get("release_date")
            .and_then(Json::as_str)
            .map(str::to_string),
        score: value
            .get("score")
            .filter(|item| !matches!(item, Json::Null))
            .cloned(),
        votes: value
            .get("votes")
            .filter(|item| !matches!(item, Json::Null))
            .cloned(),
        eps: value
            .get("eps")
            .filter(|item| !matches!(item, Json::Null))
            .cloned(),
        bgm_url: value
            .get("bgm_url")
            .and_then(Json::as_str)
            .map(str::to_string),
        raw: value.get("raw").cloned().unwrap_or(Json::Null),
    }
}

/// Rebuilds a [`DetailRow`] from its cached JSON.
fn detail_from_cache(value: &Json, source_id: &str) -> DetailRow {
    let staff = |key: &str| -> Vec<crate::api::Staff> {
        let Some(Json::Array(items)) = value.get(key) else {
            return Vec::new();
        };
        items
            .iter()
            .map(|member| crate::api::Staff {
                name: member
                    .get("name")
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_string(),
                role: member
                    .get("role")
                    .and_then(Json::as_str)
                    .map(str::to_string),
                job: member.get("job").and_then(Json::as_str).map(str::to_string),
                department: member
                    .get("department")
                    .and_then(Json::as_str)
                    .map(str::to_string),
                source: "bangumi",
            })
            .collect()
    };
    DetailRow {
        source: "bangumi",
        source_id: value
            .get("source_id")
            .and_then(Json::as_str)
            .unwrap_or(source_id)
            .to_string(),
        media_type: value
            .get("media_type")
            .and_then(Json::as_str)
            .unwrap_or("0")
            .to_string(),
        type_label: crate::api::type_label(
            value
                .get("media_type")
                .and_then(Json::as_str)
                .and_then(|text| text.parse().ok())
                .unwrap_or(0),
        ),
        title: value
            .get("title")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        original_title: value
            .get("original_title")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        overview: value
            .get("overview")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        poster_url: value
            .get("poster_url")
            .and_then(Json::as_str)
            .map(str::to_string),
        release_date: value
            .get("release_date")
            .and_then(Json::as_str)
            .map(str::to_string),
        platform: value
            .get("platform")
            .and_then(Json::as_str)
            .map(str::to_string),
        eps: value.get("eps").and_then(Json::as_i64).unwrap_or(0),
        score: value
            .get("score")
            .filter(|item| !matches!(item, Json::Null))
            .cloned(),
        votes: value
            .get("votes")
            .filter(|item| !matches!(item, Json::Null))
            .cloned(),
        genre: value
            .get("genre")
            .and_then(Json::as_str)
            .map(str::to_string),
        bgm_url: value
            .get("bgm_url")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        collection_total: value
            .get("collection_total")
            .and_then(Json::as_i64)
            .unwrap_or(0),
        cast: staff("cast"),
        crew: staff("crew"),
        raw: value.get("raw").cloned().unwrap_or(Json::Null),
    }
}

// --------------------------------------------------------------------------- //
// HTTP
// --------------------------------------------------------------------------- //

/// One `http-fetch`, returning the parsed document.
///
/// `Ok(None)` means "the upstream answered with a non-2xx status", which the Python
/// turns into `raise_for_status()` and an empty result. `Err` is a transport-level
/// failure (no response at all).
fn http_get_json(host: &mut impl Host, url: &str) -> Result<Option<Json>, String> {
    let request = HttpRequest {
        method: "GET".to_string(),
        url: url.to_string(),
        headers: vec![
            ("User-Agent".to_string(), USER_AGENT.to_string()),
            ("Accept".to_string(), ACCEPT.to_string()),
        ],
        body: None,
        timeout_ms: HTTP_TIMEOUT_MS,
    };
    let response = host.http_fetch(request)?;
    if !(200..300).contains(&response.status) {
        return Ok(None);
    }
    let text = response.text();
    json::parse(&text)
        .map(Some)
        .map_err(|error| error.to_string())
}

/// The host contract also needs the request builder for tests, because a fake host
/// matches on the URL and a wrong header would not be caught otherwise.
#[must_use]
pub fn request_headers() -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_string(), USER_AGENT.to_string()),
        ("Accept".to_string(), ACCEPT.to_string()),
    ]
}

/// Builds the request the plugin would send, without sending it. Used by the
/// request-level tests so a wrong header or timeout is a test failure rather than a
/// review comment.
#[must_use]
pub fn build_request(url: &str) -> HttpRequest {
    HttpRequest {
        method: "GET".to_string(),
        url: url.to_string(),
        headers: request_headers(),
        body: None,
        timeout_ms: HTTP_TIMEOUT_MS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shape_matches_the_recorded_headers() {
        let request = build_request("https://api.bgm.tv/v0/subjects/8");
        assert_eq!(request.method, "GET");
        assert_eq!(request.timeout_ms, 10_000);
        assert!(request
            .headers
            .contains(&("User-Agent".to_string(), USER_AGENT.to_string())));
        assert!(request
            .headers
            .contains(&("Accept".to_string(), "application/json".to_string())));
    }

    #[test]
    fn empty_payload_detection_matches_the_contract() {
        // `None` / `{}` / `[]` are empty; `""`, `0`, `false` are not
        // (03-contracts.md §8, B4 golden's 8-value table).
        assert!(is_empty_payload(&Json::Null));
        assert!(is_empty_payload(&Json::Array(Vec::new())));
        assert!(is_empty_payload(&Json::Object(Vec::new())));
        assert!(!is_empty_payload(&Json::String(String::new())));
        assert!(!is_empty_payload(&Json::Int(0)));
        assert!(!is_empty_payload(&Json::Bool(false)));
        assert!(!is_empty_payload(&Json::Float(0.0)));
    }

    #[test]
    fn relaxed_accept_requires_the_anchor_and_a_short_list() {
        assert!(relaxed_accept("攻壳机动队", "攻壳机动队", 2, "攻壳机动队"));
        assert!(!relaxed_accept("攻壳机动队", "攻壳机动队", 3, "攻壳机动队"));
        assert!(!relaxed_accept("x", "攻壳机动队", 1, "攻壳机动队"));
        // `_is_specific_search_query` needs 2+ CJK or 4+ alpha characters.
        assert!(!relaxed_accept("x", "x", 1, "x"));
    }
}
