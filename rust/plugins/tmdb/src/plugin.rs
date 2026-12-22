//! 五个导出函数，按 `scraper-name` 选择电影、剧集或合集。

use crate::api::Api;
use crate::detail::{self, Kind};
use crate::fields::{apply_fields, candidate};
use crate::{extras as payloads, resolve as chain, season};
use mt_naming::build_search_queries;
use plugin_support::types::{
    ApplyFields, Candidate, Episode, Host, InvalidInput, ResolveInput, Resolved, ScrapeContext,
    Scraper,
};

pub struct Tmdb;

plugin_support::export_scraper!(crate::plugin::Tmdb);

/// `tmdb_movie` / `tmdb_tv` / `tmdb_collection` 固定类型；`tmdb`、`auto` 等返回 `None`。
fn fixed_kind(ctx: &ScrapeContext) -> Option<Kind> {
    Kind::parse(ctx.scraper_name.strip_prefix("tmdb_")?)
}

fn target_kind(ctx: &ScrapeContext, media_type: Option<&str>) -> Kind {
    fixed_kind(ctx)
        .or_else(|| Kind::parse(media_type.or(ctx.media_type_hint.as_deref())?))
        .unwrap_or(Kind::Movie)
}

impl Scraper for Tmdb {
    fn search(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        query: &str,
        media_type: Option<&str>,
        limit: u32,
    ) -> Vec<Candidate> {
        let mut api = Api::new(host, ctx.bypass_cache);
        let rows = detail::search(&mut api, target_kind(ctx, media_type), query);
        rows.iter().take(limit as usize).map(candidate).collect()
    }

    fn detail(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
        media_type: Option<&str>,
    ) -> Option<ApplyFields> {
        let mut api = Api::new(host, ctx.bypass_cache);
        apply_fields(&detail::fetch(
            &mut api,
            target_kind(ctx, media_type),
            source_id,
        )?)
    }

    fn resolve(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        input: &ResolveInput,
    ) -> Option<Resolved> {
        let mut api = Api::new(host, ctx.bypass_cache);
        let kind = fixed_kind(ctx);
        if kind == Some(Kind::Collection) {
            return resolve_collection(&mut api, input);
        }
        let found = chain::resolve(&mut api, kind, input)?;
        Some(Resolved {
            fields: apply_fields(&found.detail)?,
            exact_match: found.exact,
            search_match_passed: !found.exact,
        })
    }

    fn episodes(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
        season: i32,
    ) -> Vec<Episode> {
        if source_id.is_empty() || !source_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Vec::new();
        }
        let mut api = Api::new(host, ctx.bypass_cache);
        season::episodes(&mut api, source_id, season)
    }

    fn extras(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        kind: &str,
        args_json: &str,
    ) -> Result<String, InvalidInput> {
        let mut api = Api::new(host, ctx.bypass_cache);
        payloads::extras(&mut api, kind, args_json)
    }
}

/// 合集没有匹配校验：每个搜索词取第一条，由调用方按标题判断是否接受。
fn resolve_collection<H: Host>(api: &mut Api<'_, H>, input: &ResolveInput) -> Option<Resolved> {
    let mut names = vec![input.search_name.as_str()];
    if input.candidate_names.is_empty() {
        names.push(&input.code);
    } else {
        names.extend(input.candidate_names.iter().map(String::as_str));
    }
    for query in build_search_queries(&names) {
        let rows = detail::search(api, Kind::Collection, &query);
        let id = rows.first().and_then(|row| row.non_empty_str("source_id"));
        let found = id.and_then(|id| detail::fetch(api, Kind::Collection, id));
        if let Some(fields) = found.as_ref().and_then(apply_fields) {
            return Some(Resolved {
                fields,
                exact_match: false,
                search_match_passed: false,
            });
        }
    }
    None
}
