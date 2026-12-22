//! WIT 记录的本机对应类型与宿主能力，使刮削逻辑可以脱离 Wasm 测试。

use crate::error::Error;
use crate::json::Json;

#[derive(Debug, Clone)]
pub struct ScrapeContext {
    pub scraper_name: String,
    pub bypass_cache: bool,
    pub media_type_hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    Full,
    TitleSearch,
}

#[derive(Debug, Clone)]
pub struct ResolveInput {
    pub mode: ResolveMode,
    pub search_name: String,
    pub clean_title: Option<String>,
    pub code: String,
    pub candidate_names: Vec<String>,
    pub movie_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Staff {
    pub name: String,
    pub role: Option<String>,
    pub job: Option<String>,
    pub department: Option<String>,
    pub person_id: Option<String>,
    pub profile_path: Option<String>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub source: String,
    pub source_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub media_type: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub overview: Option<String>,
    pub score: Option<f64>,
    pub raw_json: Option<String>,
}

/// `apply-fields` 的 31 个字段；空串一律写成 `None`。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApplyFields {
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub overview: Option<String>,
    pub actress: Option<String>,
    pub release_date: Option<String>,
    pub duration: Option<i64>,
    pub javdb_url: Option<String>,
    pub javdb_score: Option<f64>,
    pub javdb_likes: Option<i64>,
    pub javdb_thumbnails: Option<String>,
    pub cover_remote: Option<String>,
    pub backdrop_url: Option<String>,
    pub tmdb_id: Option<i64>,
    pub tmdb_type: Option<String>,
    pub tmdb_season: Option<i32>,
    pub tmdb_episode: Option<i32>,
    pub episode_title: Option<String>,
    pub episode_still: Option<String>,
    pub scraper_source: Option<String>,
    pub source_id: Option<String>,
    pub bangumi_id: Option<String>,
    pub javdb_id: Option<String>,
    pub scraper_raw: Option<String>,
    pub cast: Vec<Staff>,
    pub crew: Vec<Staff>,
    pub genre: Option<String>,
    pub keywords: Option<String>,
    pub studios: Vec<String>,
    pub tagline: Option<String>,
    pub status: Option<String>,
    pub content_rating: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub fields: ApplyFields,
    pub exact_match: bool,
    pub search_match_passed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    pub season: i32,
    pub episode: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub still_url: Option<String>,
    pub cast: Vec<Staff>,
    pub crew: Vec<Staff>,
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info = 2,
    Warn = 3,
}

pub trait Host {
    /// GET；跟随重定向、白名单与大小上限由宿主执行。
    fn http_get(&mut self, request: HttpRequest) -> Result<HttpResponse, String>;
    fn cache_get(&mut self, key: &str) -> Option<String>;
    fn cache_put(&mut self, key: &str, value: &str, ttl_secs: u32);
    fn log(&mut self, level: Level, message: &str);
    fn config_get(&mut self, key: &str) -> Option<String>;
}

/// 缓存读写，三条规则与 Python 相同：`bypass` 只跳过读，坏 JSON 当作未命中，空载荷不算命中。
pub fn cache_read(host: &mut impl Host, bypass: bool, key: &str) -> Option<Json> {
    if bypass {
        return None;
    }
    let value = crate::json::parse(&host.cache_get(key)?).ok()?;
    (!value.is_empty_payload()).then_some(value)
}

/// 一个插件的五个导出函数，方法含义见 WIT。上游没有结果时返回空值，上游失败才返回错误。
pub trait Scraper: 'static {
    fn search(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        query: &str,
        media_type: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Candidate>, Error>;

    fn detail(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
        media_type: Option<&str>,
    ) -> Result<Option<ApplyFields>, Error>;

    fn resolve(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        input: &ResolveInput,
    ) -> Result<Option<Resolved>, Error>;

    fn episodes(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        source_id: &str,
        season: i32,
    ) -> Result<Vec<Episode>, Error>;

    fn extras(
        host: &mut impl Host,
        ctx: &ScrapeContext,
        kind: &str,
        args_json: &str,
    ) -> Result<String, Error>;
}
