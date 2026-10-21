//! The `mediatree:scraper@1` component export (wasm32 only).
//!
//! A **logic-free adapter**: every method forwards to
//! [`crate::plugin::BangumiScraper`], whose behaviour is pinned by the native suite in
//! `tests/`. The only decisions here are record-to-record mappings, plus the delegation
//! of `episodes` (empty list) and `extras` (`invalid-input`), which the logic crate
//! already answers for reasons documented there.
//!
//! Compiled only for `wasm32`. `tests/wasm_component.rs` checks the target gating so a
//! host build cannot accidentally link the component plumbing.

use crate::api::Staff;
use crate::convert::ApplyFields;
use crate::plugin::{
    BangumiScraper, Candidate, Episode, Host, HttpRequest, HttpResponse, ResolveInput, ResolveMode,
    ScrapeContext, ScrapeError,
};

use crate::bindings::exports::mediatree::scraper::scraper::{
    Guest, ResolveInput as WitResolveInput,
};
use crate::bindings::mediatree::scraper::host as wit_host;
use crate::bindings::mediatree::scraper::types as wit;

/// Forwards every host capability to the imported functions.
///
/// The host enforces the manifest's `permissions.net` allowlist, manual redirect
/// re-checks, the 8 MiB body cap, `net.min_interval_ms` and the `cache.max_ttl_secs`
/// ceiling (03-contracts.md §8), so nothing is re-implemented here - which is why the
/// native tests can use a fake host without weakening any guarantee.
struct WasmHost;

impl Host for WasmHost {
    fn http_fetch(&mut self, request: HttpRequest) -> Result<HttpResponse, String> {
        let response = wit_host::http_fetch(&wit_host::HttpRequest {
            method: request.method,
            url: request.url,
            headers: request.headers,
            body: request.body,
            timeout_ms: request.timeout_ms,
        })?;
        Ok(HttpResponse {
            status: response.status,
            headers: response.headers,
            body: response.body,
        })
    }

    fn cache_get(&mut self, key: &str) -> Option<String> {
        wit_host::cache_get(key)
    }

    fn cache_put(&mut self, key: &str, value: &str, ttl_secs: u32) {
        wit_host::cache_put(key, value, ttl_secs);
    }

    fn log(&mut self, level: u8, message: &str) {
        wit_host::log(level, message);
    }

    fn config_get(&mut self, key: &str) -> Option<String> {
        wit_host::config_get(key)
    }

    fn now_unix(&mut self) -> u64 {
        wit_host::now_unix()
    }
}

fn to_wit_error(error: ScrapeError) -> wit::ScrapeError {
    match error {
        ScrapeError::NotFound => wit::ScrapeError::NotFound,
        ScrapeError::RateLimited(seconds) => wit::ScrapeError::RateLimited(seconds),
        ScrapeError::Unauthorized => wit::ScrapeError::Unauthorized,
        ScrapeError::Upstream(message) => wit::ScrapeError::Upstream(message),
        ScrapeError::InvalidInput(message) => wit::ScrapeError::InvalidInput(message),
    }
}

fn from_wit_context(ctx: &wit::ScrapeContext) -> ScrapeContext {
    ScrapeContext {
        scraper_name: ctx.scraper_name.clone(),
        bypass_cache: ctx.bypass_cache,
        library_root: ctx.library_root.clone(),
        media_type_hint: ctx.media_type_hint.clone(),
    }
}

fn from_wit_mode(mode: wit::ResolveMode) -> ResolveMode {
    match mode {
        wit::ResolveMode::Full => ResolveMode::Full,
        wit::ResolveMode::TitleSearch => ResolveMode::TitleSearch,
    }
}

fn to_wit_staff(member: &Staff) -> wit::Staff {
    wit::Staff {
        name: member.name.clone(),
        role: member.role.clone(),
        job: member.job.clone(),
        department: member.department.clone(),
        // Bangumi's infobox has no person ids or profile images
        // (`bangumi.py:40-76` sets only name/role/job/department/source).
        person_id: None,
        profile_path: None,
        source: Some(member.source.to_string()),
    }
}

fn to_wit_fields(fields: &ApplyFields) -> wit::ApplyFields {
    wit::ApplyFields {
        title: fields.title.clone(),
        original_title: fields.original_title.clone(),
        overview: fields.overview.clone(),
        actress: fields.actress.clone(),
        release_date: fields.release_date.clone(),
        duration: fields.duration,
        javdb_url: fields.javdb_url.clone(),
        javdb_score: fields.javdb_score,
        javdb_likes: fields.javdb_likes,
        javdb_thumbnails: fields.javdb_thumbnails.clone(),
        cover_remote: fields.cover_remote.clone(),
        backdrop_url: fields.backdrop_url.clone(),
        tmdb_id: fields.tmdb_id,
        tmdb_type: fields.tmdb_type.clone(),
        tmdb_season: fields.tmdb_season,
        tmdb_episode: fields.tmdb_episode,
        episode_title: fields.episode_title.clone(),
        episode_still: fields.episode_still.clone(),
        scraper_source: fields.scraper_source.clone(),
        source_id: fields.source_id.clone(),
        bangumi_id: fields.bangumi_id.clone(),
        javdb_id: fields.javdb_id.clone(),
        scraper_raw: fields.scraper_raw.clone(),
        cast: fields.cast.iter().map(to_wit_staff).collect(),
        crew: fields.crew.iter().map(to_wit_staff).collect(),
        genre: fields.genre.clone(),
        keywords: fields.keywords.clone(),
        studios: fields.studios.clone(),
        tagline: fields.tagline.clone(),
        status: fields.status.clone(),
        content_rating: fields.content_rating.clone(),
    }
}

fn to_wit_candidate(candidate: &Candidate) -> wit::Candidate {
    wit::Candidate {
        source: candidate.source.clone(),
        source_id: candidate.source_id.clone(),
        title: candidate.title.clone(),
        original_title: candidate.original_title.clone(),
        year: candidate.year,
        media_type: candidate.media_type.clone(),
        poster_url: candidate.poster_url.clone(),
        backdrop_url: candidate.backdrop_url.clone(),
        overview: candidate.overview.clone(),
        score: candidate.score,
        raw_json: candidate.raw_json.clone(),
    }
}

fn to_wit_episode(episode: &Episode) -> wit::Episode {
    wit::Episode {
        season: episode.season,
        episode: episode.episode,
        title: episode.title.clone(),
        overview: episode.overview.clone(),
        still_url: episode.still_url.clone(),
        cast: episode.cast.iter().map(to_wit_staff).collect(),
        crew: episode.crew.iter().map(to_wit_staff).collect(),
    }
}

/// The exported component. Every method is a one-line delegation.
struct Component;

impl Guest for Component {
    fn search(
        ctx: wit::ScrapeContext,
        query: String,
        media_type: Option<String>,
        limit: u32,
    ) -> Result<Vec<wit::Candidate>, wit::ScrapeError> {
        let mut host = WasmHost;
        let context = from_wit_context(&ctx);
        BangumiScraper
            .search(&mut host, &context, &query, media_type.as_deref(), limit)
            .map(|candidates| candidates.iter().map(to_wit_candidate).collect())
            .map_err(to_wit_error)
    }

    fn detail(
        ctx: wit::ScrapeContext,
        source_id: String,
        media_type: Option<String>,
    ) -> Result<Option<wit::ApplyFields>, wit::ScrapeError> {
        let mut host = WasmHost;
        let context = from_wit_context(&ctx);
        BangumiScraper
            .detail(&mut host, &context, &source_id, media_type.as_deref())
            .map(|fields| fields.as_ref().map(to_wit_fields))
            .map_err(to_wit_error)
    }

    fn resolve(
        ctx: wit::ScrapeContext,
        input: WitResolveInput,
    ) -> Result<Option<wit::Resolved>, wit::ScrapeError> {
        let mut host = WasmHost;
        let context = from_wit_context(&ctx);
        let resolve_input = ResolveInput {
            mode: from_wit_mode(input.mode),
            search_name: input.search_name,
            clean_title: input.clean_title,
            code: input.code,
            candidate_names: input.candidate_names,
            movie_json: input.movie_json,
        };
        // `mode` is mapped and then ignored by the logic crate: `full_scrape` has one
        // behaviour (`bangumi_scraper.py:46-209`) and the mode only tells the
        // orchestrator which call to make. `clean-title` is not forwarded either: the
        // logic crate recomputes it exactly as the frozen Python does
        // (`bangumi_scraper.py:62`).
        BangumiScraper
            .resolve(
                &mut host,
                &context,
                &resolve_input.search_name,
                &resolve_input.code,
                &resolve_input.candidate_names,
            )
            .map(|resolved| {
                resolved.map(|resolved| wit::Resolved {
                    fields: to_wit_fields(&resolved.fields),
                    exact_match: resolved.exact_match,
                    search_match_passed: resolved.search_match_passed,
                })
            })
            .map_err(to_wit_error)
    }

    fn episodes(
        ctx: wit::ScrapeContext,
        source_id: String,
        season: i32,
    ) -> Result<Vec<wit::Episode>, wit::ScrapeError> {
        let mut host = WasmHost;
        let context = from_wit_context(&ctx);
        BangumiScraper
            .episodes(&mut host, &context, &source_id, season)
            .map(|episodes| episodes.iter().map(to_wit_episode).collect())
            .map_err(to_wit_error)
    }

    fn extras(
        ctx: wit::ScrapeContext,
        kind: String,
        args_json: String,
    ) -> Result<String, wit::ScrapeError> {
        let mut host = WasmHost;
        let context = from_wit_context(&ctx);
        BangumiScraper
            .extras(&mut host, &context, &kind, &args_json)
            .map_err(to_wit_error)
    }
}

/// The `export!` macro emits the component's canonical-ABI shims. It lives in its own
/// module with one narrow `#[allow(unsafe_code)]`, the same shape E6's reference
/// component uses, because the generated shims are `unsafe extern "C"` and the rest of
/// this crate is checked under `deny(unsafe_code)`.
#[allow(unsafe_code)]
mod export {
    use super::Component;

    crate::bindings::export!(Component with_types_in crate::bindings);
}
