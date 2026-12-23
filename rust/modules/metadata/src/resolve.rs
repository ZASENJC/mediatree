//! 对一部影片依次尝试回退链上的刮削器，并判断结果能不能用。

use std::collections::BTreeSet;

use mt_localmeta::{split_path, DirCache, DiskFs};
use mt_naming::py::{path_name, path_stem, strip};
use mt_naming::{
    clean_search_title, dir_videos, extract_imdb_id, extract_jav_code, first_tmdb_token,
    is_exact_title, is_season_folder, parse_anime_filename, release_year, short_title,
    title_and_year, title_matches,
};
use mt_store::pyjson::{py_json_dumps, Value as PyValue};
use mt_store::Row;
use serde_json::{json, Map, Value};

use crate::fields::Scraped;
use crate::module::Metadata;
use crate::nfo::Local;
use crate::outage::Outages;
use crate::plugin::{plugin_of, Context, PluginError, TMDB};
use crate::scrapers::{Scrapers, JAVDATABASE, MOVIE_SEARCH, TV_SEARCH};

/// 交给插件的影片列。
const MOVIE_COLUMNS: [&str; 19] = [
    "id",
    "code",
    "folder_levels",
    "path",
    "title",
    "cover_local",
    "cover_remote",
    "javdb_url",
    "local_metadata",
    "tmdb_id",
    "tmdb_type",
    "tmdb_season",
    "tmdb_episode",
    "clean_title",
    "episode_number",
    "display_title",
    "source_id",
    "bangumi_id",
    "javdb_id",
];

/// 影片行里说明它匹配到哪里的列。
const MATCH_COLUMNS: [&str; 8] = [
    "title",
    "cover_remote",
    "javdb_url",
    "tmdb_id",
    "tmdb_type",
    "source_id",
    "bangumi_id",
    "javdb_id",
];

/// 凭什么认出一部影片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clues {
    /// 目录名，加上影片行里的内容。
    Folder,
    /// 只凭自己的文件名，用于平铺存放的影片（DIFF-122）。扫描给它们填的番号是同目录里
    /// 第一个，也不能用。
    File {
        has_codes: bool,
        /// 已有的匹配是它自己的，不是以前按目录写的。
        trusts_match: bool,
    },
    /// 直接放在媒体库根目录的一部剧，和它的集数。
    Show {
        title: String,
        episodes: usize,
        fills_library: bool,
    },
}

/// 要刮削的对象，以及认出它用的线索。
#[derive(Debug, Clone)]
pub struct Subject {
    pub search_name: String,
    /// 影片自己的番号。
    pub code: String,
    /// 其他候选名，顺序影响搜索词。
    pub names: Vec<String>,
    pub movie: Map<String, Value>,
    pub local: Local,
}

/// 目录的上级，没有时为空字符串。
#[must_use]
pub fn parent_of(folder: &str) -> &str {
    folder.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// 搜索用的名字：季目录用上级目录的名字。
#[must_use]
pub fn search_name(folder: &str) -> &str {
    let (name, parent) = (path_name(folder), path_name(parent_of(folder)));
    if is_season_folder(name) && !parent.is_empty() {
        parent
    } else {
        name
    }
}

/// 平铺存放的影片用来搜索的名字：片名和年份。没有括号的年份可能是片名的一部分，
/// 插件要分得出来，所以不给它加括号。
fn film_name(stem: &str) -> String {
    let stated = release_year(stem).zip(title_and_year(stem));
    match stated.filter(|(stated, (_, year))| stated.year == *year) {
        Some((stated, (title, year))) if stated.is_bracketed => format!("{title} ({year})"),
        Some((_, (title, year))) => format!("{title} {year}"),
        None => stem.to_owned(),
    }
}

/// 影片行里插件会用到的列。
#[must_use]
pub fn movie_columns(row: &Row) -> Map<String, Value> {
    MOVIE_COLUMNS
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), sdk::web::to_json(row.get(name)?))))
        .collect()
}

/// 影片行，加上插件判断电影还是剧集要看的目录情况。插件不能读文件系统。
async fn movie_facts(row: &Row) -> Map<String, Value> {
    let mut movie = movie_columns(row);
    let folder = split_path(row.text("path").unwrap_or("")).0.to_owned();
    let videos = sdk::web::blocking(move || {
        let listing = DirCache::new(&DiskFs).list(&folder);
        listing.map(|listing| dir_videos(listing.files()))
    });
    let videos = videos.await.unwrap_or_default();
    movie.insert("directory_video_count".to_owned(), json!(videos.count));
    let has_episodes = json!(videos.has_episode_pattern);
    movie.insert("directory_has_episodes".to_owned(), has_episodes);
    movie
}

impl Clues {
    /// 影片的番号，没有时是片名。
    #[must_use]
    pub fn code(&self, row: &Row) -> String {
        let path = row.text("path").unwrap_or("");
        match self {
            Self::Folder => row.text("code").unwrap_or("").to_owned(),
            Self::File { has_codes, .. } => {
                let code = has_codes.then(|| extract_jav_code(path_stem(path)));
                let title = || parse_anime_filename(path_name(path)).clean_title;
                code.flatten().unwrap_or_else(title)
            }
            Self::Show { title, .. } => title.clone(),
        }
    }

    /// 交给插件的影片行。
    async fn facts(&self, row: &Row) -> Map<String, Value> {
        let (has_code, trusts_match, videos, has_episodes) = match self {
            Self::Folder => return movie_facts(row).await,
            Self::File {
                has_codes,
                trusts_match,
            } => {
                let stem = path_stem(row.text("path").unwrap_or(""));
                let has_code = *has_codes && extract_jav_code(stem).is_some();
                (has_code, *trusts_match, 1, false)
            }
            Self::Show { episodes, .. } => (false, true, *episodes, true),
        };
        let mut movie = movie_columns(row);
        if !trusts_match {
            for column in MATCH_COLUMNS {
                movie.insert(column.to_owned(), Value::Null);
            }
        }
        let local = row.text("local_metadata").unwrap_or("");
        let mut local: Map<_, _> = serde_json::from_str(local).unwrap_or_default();
        local.insert("jav_code_explicit".to_owned(), json!(has_code));
        for (column, value) in [
            ("local_metadata", json!(Value::Object(local).to_string())),
            ("code", json!(self.code(row))),
            ("directory_video_count", json!(videos)),
            ("directory_has_episodes", json!(has_episodes)),
        ] {
            movie.insert(column.to_owned(), value);
        }
        movie
    }
}

impl Subject {
    /// 自动刮削和重新刮削。
    pub async fn new(row: &Row, clues: &Clues) -> Self {
        let path = row.text("path").unwrap_or("");
        let (stem, code) = (path_stem(path), clues.code(row));
        let (search_name, names) = match clues {
            Clues::Folder => return Self::of_folder(row).await,
            Clues::File { .. } => {
                let title = parse_anime_filename(path_name(path)).clean_title;
                (film_name(stem), vec![title, stem.to_owned()])
            }
            Clues::Show { title, .. } => {
                // 文件名里还有集标题，只在写了来源 ID 时才有用。
                let has_id = extract_imdb_id(stem).is_some() || first_tmdb_token(&[stem]).is_some();
                let mut names = vec![title.clone()];
                names.extend(has_id.then(|| stem.to_owned()));
                (title.clone(), names)
            }
        };
        Self {
            search_name,
            names: names.into_iter().chain([code.clone()]).collect(),
            code,
            movie: clues.facts(row).await,
            local: Local::read(row, clues).await,
        }
    }

    async fn of_folder(row: &Row) -> Self {
        let text = |name: &str| row.text(name).unwrap_or("").to_owned();
        let folder = text("folder_levels");
        let search_name = search_name(&folder).to_owned();
        let code = text("code");
        let names = vec![
            strip(&text("clean_title")).to_owned(),
            path_name(&folder).to_owned(),
            path_name(parent_of(&folder)).to_owned(),
            path_stem(&text("path")).to_owned(),
            text("title"),
            text("display_title"),
            code.clone(),
            search_name.clone(),
        ];
        Self {
            search_name,
            code,
            names,
            movie: movie_facts(row).await,
            local: Local::read(row, &Clues::Folder).await,
        }
    }

    /// 用户自己输入了搜索词。
    pub async fn searched(row: &Row, clues: &Clues, query: &str) -> Self {
        let code = clues.code(row);
        let movie = clues.facts(row).await;
        let title = movie.get("title").and_then(Value::as_str).unwrap_or("");
        Self {
            search_name: query.to_owned(),
            names: vec![query.to_owned(), title.to_owned(), code.clone()],
            code,
            movie,
            local: Local::default(),
        }
    }

    /// 用户给整个目录输入了搜索词。`row` 是代表影片，只用到它的番号和本地资料。
    #[must_use]
    pub fn folder(folder: &str, row: &Row, query: &str, scraper: &str) -> Self {
        let code = row.text("code").unwrap_or("");
        let mut subject = Self {
            search_name: query.to_owned(),
            code: if code.is_empty() { query } else { code }.to_owned(),
            names: Vec::new(),
            movie: Map::new(),
            local: Local::default(),
        };
        if scraper == JAVDATABASE {
            let local = row.get("local_metadata").map(sdk::web::to_json);
            let local = local.unwrap_or_default();
            subject.movie.insert("local_metadata".to_owned(), local);
        } else {
            let names = [path_name(folder), search_name(folder), query, code];
            subject.names = names.map(str::to_owned).to_vec();
        }
        subject
    }

    /// 既没有片名可搜，也没有编号可查。
    #[must_use]
    pub fn is_unnamed(&self) -> bool {
        self.search_name.is_empty() && self.local.id.is_none()
    }

    fn clean_title(&self) -> String {
        let mut names = vec![self.search_name.as_str()];
        names.extend(self.names.iter().map(String::as_str));
        clean_search_title(&names)
    }

    fn is_named_with_id(&self) -> bool {
        let mut names = self.names.iter();
        names.any(|name| extract_imdb_id(name).is_some()) || first_tmdb_token(&self.names).is_some()
    }

    /// NFO 里能用于 `scraper` 的编号。名字里的编号优先。
    fn listed_id(&self, scraper: &str) -> Option<&str> {
        let id = self.local.id.as_ref()?.for_scraper(scraper)?;
        (!self.is_named_with_id()).then_some(id)
    }

    /// 指定了它在这个来源的编号：写在名字或 NFO 里，或者以前匹配过。
    fn has_id_of(&self, scraper: &str) -> bool {
        let stored = |name: &str| match self.movie.get(name) {
            Some(Value::Number(id)) => id.as_i64() != Some(0),
            Some(Value::String(id)) => !id.is_empty(),
            _ => false,
        };
        match plugin_of(scraper) {
            TMDB => {
                stored("tmdb_id") || self.is_named_with_id() || self.listed_id(scraper).is_some()
            }
            "bangumi" => stored("bangumi_id"),
            _ => false,
        }
    }

    fn matches(&self, title: &str) -> bool {
        title_matches(title, &self.search_name, Some(&self.code))
            || is_exact_title(title, &self.search_name)
    }
}

/// 回退链走完的结果。
#[derive(Debug, Default)]
pub struct Attempt {
    pub found: Option<Found>,
    /// 每一步没有成功的原因。
    pub failures: Vec<String>,
    /// 插件的故障，“没找到”不算。
    pub errors: Vec<PluginError>,
    /// 首选来源用不了，换一部影片再试也一样。
    pub fatal: bool,
    /// 因为连不上而跳过的插件。
    pub paused: BTreeSet<String>,
    /// 影片指定了编号，来源却出了错。别的来源搜到的可能是另一部，所以整条链停下（DIFF-108）。
    pub held: bool,
}

/// 可以写入的结果。
#[derive(Debug)]
pub struct Found {
    /// 给出结果的那一步。
    pub step: String,
    pub scraped: Scraped,
    /// 标题对不上、只是搜索命中时，留给用户确认的内容。
    pub review: Option<String>,
}

/// 回退链的执行条件。
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub library: &'a str,
    pub bypass_cache: bool,
    /// 核对标题。用户自己给出搜索词时不核对。
    pub check_title: bool,
    /// 跳过连不上的来源。只用于整库任务，用户点的单次操作每次都真的去试。
    pub outages: Option<&'a Outages>,
}

impl Metadata {
    pub async fn run_chain(
        &self,
        scrapers: &Scrapers,
        chain: &[String],
        subject: &Subject,
        options: Options<'_>,
    ) -> Attempt {
        let mut attempt = Attempt::default();
        for (index, step) in chain.iter().enumerate() {
            let known = attempt.errors.len();
            let scraped = self
                .run_step(scrapers, step, subject, options, &mut attempt)
                .await;
            let Some(mut scraped) = scraped else {
                let reasons: Vec<_> = attempt.errors[known..]
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                attempt.failures.push(match reasons.as_slice() {
                    [] => format!("{step}: no result"),
                    _ => format!("{step}: {}", reasons.join("，")),
                });
                let first = attempt.errors.first().filter(|_| index == 0);
                attempt.fatal = first.is_some_and(|error| {
                    error.reason.is_fatal() && error.plugin == plugin_of(step)
                });
                if attempt.fatal || attempt.held {
                    break;
                }
                continue;
            };
            let titled =
                subject.matches(scraped.title()) || subject.matches(scraped.text("original_title"));
            let accepted = !options.check_title
                || step == JAVDATABASE
                || scraped.exact
                || scraped.matched
                || titled;
            if !accepted {
                let title = scraped.title();
                attempt
                    .failures
                    .push(format!("{step}: title mismatch '{title}'"));
                continue;
            }
            let relaxed = options.check_title && !scraped.exact && scraped.matched && !titled;
            let review = relaxed.then(|| review(step, subject, &scraped));
            subject.local.prefer(&mut scraped.fields);
            attempt.found = Some(Found {
                review,
                step: step.clone(),
                scraped,
            });
            break;
        }
        if let Some(outages) = options.outages {
            let unreachable = attempt.errors.iter().filter(|e| e.reason.is_unreachable());
            let plugins: BTreeSet<_> = unreachable.map(|error| &error.plugin).collect();
            for plugin in plugins {
                outages.record(plugin, false);
            }
        }
        attempt
    }

    async fn run_step(
        &self,
        scrapers: &Scrapers,
        step: &str,
        subject: &Subject,
        options: Options<'_>,
        attempt: &mut Attempt,
    ) -> Option<Scraped> {
        let (scraper, title_only) = match step {
            TV_SEARCH => ("tmdb_tv", true),
            MOVIE_SEARCH => ("tmdb_movie", true),
            // 只剩一种 TMDB 刮削器可用时，`auto` 只查这一种。
            "auto" => match (
                scrapers.has_builtin("tmdb_movie"),
                scrapers.has_builtin("tmdb_tv"),
            ) {
                (true, true) => ("auto", false),
                (true, false) => ("tmdb_movie", false),
                (false, true) => ("tmdb_tv", false),
                (false, false) => ("bangumi", false),
            },
            other => (other, false),
        };
        let clean_title = subject.clean_title();
        let mut input = json!({
            "mode": if title_only { "title-search" } else { "full" },
            "search_name": subject.search_name,
            "code": subject.code,
            "candidate_names": subject.names,
            "movie_json": Value::Object(subject.movie.clone()).to_string(),
        });
        if title_only {
            input["clean_title"] = json!(clean_title);
            input["candidate_names"] = json!([]);
        } else if let Some(id) = subject.listed_id(scraper) {
            let names = subject.names.iter().map(String::as_str);
            input["candidate_names"] = names.chain([id]).collect();
        }
        if scraper == "bangumi" && step != "auto" {
            return self
                .resolve(scraper, input, subject, options, attempt)
                .await;
        }
        if scraper != "bangumi" {
            let known = attempt.errors.len();
            let found = self
                .resolve(scraper, input, subject, options, attempt)
                .await;
            // 令牌失效时改用 Bangumi，会把较差的结果当作已完成保存下来（DIFF-109）。
            let mut errors = attempt.errors[known..].iter();
            let fatal = errors.any(|error| error.reason.is_fatal());
            if found.is_some() || fatal || attempt.held {
                return found;
            }
        }
        // 很短的片名要连同年份交给它（DIFF-144）。
        let name = match short_title(&subject.search_name) {
            Some(_) => subject.search_name.clone(),
            None => clean_title,
        };
        if name.is_empty() || !scrapers.falls_back(step) {
            return None;
        }
        let input = json!({
            "mode": "full",
            "search_name": name,
            "code": subject.code,
            "candidate_names": [],
        });
        self.resolve("bangumi", input, subject, options, attempt)
            .await
    }

    async fn resolve(
        &self,
        scraper: &str,
        input: Value,
        subject: &Subject,
        options: Options<'_>,
        attempt: &mut Attempt,
    ) -> Option<Scraped> {
        let plugin = plugin_of(scraper);
        if options
            .outages
            .is_some_and(|outages| !outages.allows(plugin))
        {
            attempt.paused.insert(plugin.to_owned());
            attempt.held |= subject.has_id_of(scraper);
            return None;
        }
        let context = Context {
            scraper,
            library: options.library,
            bypass_cache: options.bypass_cache,
        };
        let result = self.plugins.resolve(context, input).await;
        let unreachable = |error: &PluginError| error.reason.is_unreachable();
        if let Some(outages) = options.outages {
            if !result.as_ref().is_err_and(unreachable) {
                outages.record(plugin, true);
            }
        }
        result.unwrap_or_else(|error| {
            attempt.errors.push(error);
            attempt.held |= subject.has_id_of(scraper);
            None
        })
    }
}

/// `movies.review_candidates` 的内容。
fn review(step: &str, subject: &Subject, scraped: &Scraped) -> String {
    let source = match scraped.source() {
        "" => step,
        source => source,
    };
    py_json_dumps(&PyValue::object([
        ("search_name", PyValue::from(subject.search_name.as_str())),
        ("code", PyValue::from(subject.code.as_str())),
        ("matched_title", PyValue::from(scraped.title())),
        (
            "matched_original_title",
            PyValue::from(scraped.text("original_title")),
        ),
        ("scraper", PyValue::from(step)),
        ("source_id", PyValue::from(scraped.source_id())),
        ("source", PyValue::from(source)),
    ]))
}
