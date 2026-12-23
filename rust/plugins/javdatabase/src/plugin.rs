//! 五个导出函数。只有按番号查找一种能力，没有剧集与透传。

use crate::fields::{apply_fields, candidate, code_is_not_explicit};
use crate::site::Site;
use plugin_support::error::Error;
use plugin_support::types::{
    ApplyFields, Candidate, Episode, Host, ResolveInput, Resolved, ScrapeContext, Scraper,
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
    ) -> Result<Vec<Candidate>, Error> {
        let row = Site::new(host, ctx.bypass_cache).movie(query)?;
        let found = row.as_ref().and_then(candidate);
        Ok(found.into_iter().take(limit as usize).collect())
    }

    fn detail(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
        _media_type: Option<&str>,
    ) -> Result<Option<ApplyFields>, Error> {
        let row = Site::new(host, ctx.bypass_cache).movie(source_id)?;
        Ok(row.as_ref().and_then(apply_fields))
    }

    fn resolve(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        input: &ResolveInput,
    ) -> Result<Option<Resolved>, Error> {
        if code_is_not_explicit(input.movie_json.as_deref()) {
            return Ok(None);
        }
        let code = if input.code.is_empty() {
            &input.search_name
        } else {
            &input.code
        };
        let fields = Self::detail(host, ctx, code, None)?;
        Ok(fields.map(|fields| Resolved {
            fields,
            exact_match: true,
            search_match_passed: false,
        }))
    }

    fn episodes(
        _host: &mut impl Host,
        _ctx: &ScrapeContext,
        _source_id: &str,
        _season: i32,
    ) -> Result<Vec<Episode>, Error> {
        Ok(Vec::new())
    }

    fn extras(
        _host: &mut impl Host,
        _ctx: &ScrapeContext,
        kind: &str,
        _args_json: &str,
    ) -> Result<String, Error> {
        Err(Error::InvalidInput(format!("不支持的能力：{kind}")))
    }
}
