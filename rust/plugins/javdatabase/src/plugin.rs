//! 五个导出函数。只有按番号查找一种能力，没有剧集与透传。

use crate::fields::{apply_fields, candidate, code_is_not_explicit};
use crate::site::Site;
use plugin_support::types::{
    ApplyFields, Candidate, Episode, Host, InvalidInput, ResolveInput, Resolved, ScrapeContext,
    Scraper,
};

pub struct Javdatabase;

plugin_support::export_scraper!(crate::plugin::Javdatabase);

impl Scraper for Javdatabase {
    fn search(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        query: &str,
        _media_type: Option<&str>,
        limit: u32,
    ) -> Vec<Candidate> {
        let row = Site::new(host, ctx.bypass_cache).movie(query);
        let found = row.as_ref().and_then(candidate);
        found.into_iter().take(limit as usize).collect()
    }

    fn detail(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
        _media_type: Option<&str>,
    ) -> Option<ApplyFields> {
        apply_fields(&Site::new(host, ctx.bypass_cache).movie(source_id)?)
    }

    fn resolve(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        input: &ResolveInput,
    ) -> Option<Resolved> {
        if code_is_not_explicit(input.movie_json.as_deref()) {
            return None;
        }
        let code = if input.code.is_empty() {
            &input.search_name
        } else {
            &input.code
        };
        Some(Resolved {
            fields: Self::detail(host, ctx, code, None)?,
            exact_match: true,
            search_match_passed: false,
        })
    }

    fn episodes(
        _host: &mut impl Host,
        _ctx: &ScrapeContext,
        _source_id: &str,
        _season: i32,
    ) -> Vec<Episode> {
        Vec::new()
    }

    fn extras(
        _host: &mut impl Host,
        _ctx: &ScrapeContext,
        kind: &str,
        _args_json: &str,
    ) -> Result<String, InvalidInput> {
        Err(InvalidInput(format!("不支持的能力：{kind}")))
    }
}
