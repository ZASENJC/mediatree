//! WIT 边界上的类型转换，没有刮削逻辑。

use crate::bindings::exports::mediatree::scraper::scraper::{
    Guest, ResolveInput as WitResolveInput,
};
use crate::bindings::mediatree::scraper::{host as wit_host, types as wit};
use crate::error::Error;
use crate::types::{
    ApplyFields, Candidate, Episode, Host, HttpRequest, HttpResponse, Level, ResolveInput,
    ResolveMode, Resolved, ScrapeContext, Scraper, Staff,
};
use std::marker::PhantomData;

struct WasmHost;

impl Host for WasmHost {
    fn http_get(&mut self, request: HttpRequest) -> Result<HttpResponse, String> {
        let response = wit_host::http_fetch(&wit_host::HttpRequest {
            method: "GET".to_string(),
            url: request.url,
            headers: request.headers,
            body: None,
            // As long as the user allows.
            timeout_ms: 0,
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

    fn log(&mut self, level: Level, message: &str) {
        wit_host::log(level as u8, message);
    }

    fn config_get(&mut self, key: &str) -> Option<String> {
        wit_host::config_get(key)
    }
}

impl From<Error> for wit::ScrapeError {
    fn from(error: Error) -> Self {
        match error {
            Error::RateLimited(seconds) => wit::ScrapeError::RateLimited(seconds),
            Error::Unauthorized => wit::ScrapeError::Unauthorized,
            Error::Blocked(message) | Error::Upstream(message) => {
                wit::ScrapeError::Upstream(message)
            }
            Error::InvalidInput(message) => wit::ScrapeError::InvalidInput(message),
        }
    }
}

impl From<wit::ScrapeContext> for ScrapeContext {
    fn from(ctx: wit::ScrapeContext) -> Self {
        ScrapeContext {
            scraper_name: ctx.scraper_name,
            bypass_cache: ctx.bypass_cache,
            media_type_hint: ctx.media_type_hint,
        }
    }
}

impl From<WitResolveInput> for ResolveInput {
    fn from(input: WitResolveInput) -> Self {
        ResolveInput {
            mode: match input.mode {
                wit::ResolveMode::Full => ResolveMode::Full,
                wit::ResolveMode::TitleSearch => ResolveMode::TitleSearch,
            },
            search_name: input.search_name,
            clean_title: input.clean_title,
            code: input.code,
            candidate_names: input.candidate_names,
            movie_json: input.movie_json,
        }
    }
}

impl From<Staff> for wit::Staff {
    fn from(member: Staff) -> Self {
        wit::Staff {
            name: member.name,
            role: member.role,
            job: member.job,
            department: member.department,
            person_id: member.person_id,
            profile_path: member.profile_path,
            source: member.source,
        }
    }
}

fn staff(list: Vec<Staff>) -> Vec<wit::Staff> {
    list.into_iter().map(Into::into).collect()
}

impl From<ApplyFields> for wit::ApplyFields {
    fn from(fields: ApplyFields) -> Self {
        wit::ApplyFields {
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
            cast: staff(fields.cast),
            crew: staff(fields.crew),
            genre: fields.genre,
            keywords: fields.keywords,
            studios: fields.studios,
            tagline: fields.tagline,
            status: fields.status,
            content_rating: fields.content_rating,
        }
    }
}

impl From<Candidate> for wit::Candidate {
    fn from(candidate: Candidate) -> Self {
        wit::Candidate {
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
        }
    }
}

impl From<Resolved> for wit::Resolved {
    fn from(resolved: Resolved) -> Self {
        wit::Resolved {
            fields: resolved.fields.into(),
            exact_match: resolved.exact_match,
            search_match_passed: resolved.search_match_passed,
        }
    }
}

impl From<Episode> for wit::Episode {
    fn from(episode: Episode) -> Self {
        wit::Episode {
            season: episode.season,
            episode: episode.episode,
            title: episode.title,
            overview: episode.overview,
            still_url: episode.still_url,
            cast: staff(episode.cast),
            crew: staff(episode.crew),
        }
    }
}

/// `S` 的组件形式，由 [`crate::export_scraper`] 导出。
pub struct Component<S>(PhantomData<S>);

impl<S: Scraper> Guest for Component<S> {
    fn search(
        ctx: wit::ScrapeContext,
        query: String,
        media_type: Option<String>,
        limit: u32,
    ) -> Result<Vec<wit::Candidate>, wit::ScrapeError> {
        let found = S::search(
            &mut WasmHost,
            &ctx.into(),
            &query,
            media_type.as_deref(),
            limit,
        )?;
        Ok(found.into_iter().map(Into::into).collect())
    }

    fn detail(
        ctx: wit::ScrapeContext,
        source_id: String,
        media_type: Option<String>,
    ) -> Result<Option<wit::ApplyFields>, wit::ScrapeError> {
        let found = S::detail(
            &mut WasmHost,
            &ctx.into(),
            &source_id,
            media_type.as_deref(),
        )?;
        Ok(found.map(Into::into))
    }

    fn resolve(
        ctx: wit::ScrapeContext,
        input: WitResolveInput,
    ) -> Result<Option<wit::Resolved>, wit::ScrapeError> {
        let found = S::resolve(&mut WasmHost, &ctx.into(), &input.into())?;
        Ok(found.map(Into::into))
    }

    fn episodes(
        ctx: wit::ScrapeContext,
        source_id: String,
        season: i32,
    ) -> Result<Vec<wit::Episode>, wit::ScrapeError> {
        let found = S::episodes(&mut WasmHost, &ctx.into(), &source_id, season)?;
        Ok(found.into_iter().map(Into::into).collect())
    }

    fn extras(
        ctx: wit::ScrapeContext,
        kind: String,
        args_json: String,
    ) -> Result<String, wit::ScrapeError> {
        Ok(S::extras(&mut WasmHost, &ctx.into(), &kind, &args_json)?)
    }
}
