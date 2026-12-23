//! 已经匹配过的目录后来加入了影片：沿用已有的匹配，只给缺资料的影片补上（DIFF-114）。
//!
//! 补过的影片有了编号，下次扫描就不再处理，来源里没有的集也不会反复请求。

use mt_localmeta::extract_year_from_name;
use mt_naming::py::{path_name, path_stem};
use mt_naming::{extract_jav_code, normalize_title_key};
use mt_store::queries::metadata::stored_movie;
use mt_store::Row;
use serde_json::{json, Map, Value};

use crate::episodes::{episode_number, numbered, season_of};
use crate::fields::Scraped;
use crate::library::{internal, Job, Outcome};
use crate::module::Metadata;
use crate::nfo::Local;
use crate::plugin::{plugin_of, Context};
use crate::resolve::Clues;
use crate::scrapers::{COLLECTION, JAVDATABASE};
use crate::write::{seen, FolderWrite};

/// 来源已经查不到时，从匹配过的影片照抄的列。
const COPIED: [&str; 13] = [
    "title",
    "original_title",
    "overview",
    "release_date",
    "cover_remote",
    "fanart_local",
    "tmdb_id",
    "tmdb_type",
    "scraper_source",
    "source_id",
    "bangumi_id",
    "javdb_id",
    "javdb_url",
];

/// 影片匹配到的条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    scraper: String,
    id: String,
}

impl Match {
    #[must_use]
    pub fn of(row: &Row) -> Option<Self> {
        let text = |name: &str| row.text(name).filter(|text| !text.is_empty());
        let tmdb = row.integer("tmdb_id").filter(|id| *id != 0);
        let tmdb = tmdb.map(|id| id.to_string());
        let javdb = text("javdb_id").or(text("javdb_url"));
        // 旧版本没有记录来源。
        let source = text("scraper_source").unwrap_or(if tmdb.is_some() {
            "tmdb"
        } else if text("bangumi_id").is_some() {
            "bangumi"
        } else if javdb.is_some() {
            JAVDATABASE
        } else {
            ""
        });
        let stored = text("source_id").map(str::to_owned);
        let (scraper, id) = match source {
            "bangumi" => (source, text("bangumi_id").map(str::to_owned).or(stored)),
            JAVDATABASE | "javdb" => (JAVDATABASE, stored.or(javdb.map(str::to_owned))),
            _ if source.starts_with("tmdb") => {
                let scraper = match text("tmdb_type") {
                    Some("tv") => "tmdb_tv",
                    Some("collection") => COLLECTION,
                    _ => "tmdb_movie",
                };
                (scraper, tmdb.or(stored))
            }
            _ => (source, stored),
        };
        let scraper = scraper.to_owned();
        id.map(|id| Self { scraper, id })
    }

    fn media_type(&self) -> Option<&'static str> {
        match self.scraper.as_str() {
            "tmdb_tv" | "bangumi" => Some("tv"),
            COLLECTION => Some("collection"),
            "tmdb_movie" | JAVDATABASE => Some("movie"),
            _ => None,
        }
    }

    /// 目录里的影片都属于这个条目，不用看文件名：番剧的文件名常是罗马音或缩写，与目录名对不上。
    fn covers(&self, row: &Row) -> bool {
        match self.scraper.as_str() {
            "tmdb_tv" | COLLECTION => true,
            "tmdb_movie" | JAVDATABASE => false,
            _ => episode_number(path(row)).is_some(),
        }
    }
}

pub type Matched<'a> = (&'a Row, Match);

/// 目录里最多影片用的匹配，一样多时取最早的。
pub fn most_common<'m, 'a>(matched: &'m [Matched<'a>]) -> Option<&'m Matched<'a>> {
    let mut groups: Vec<(&Matched<'a>, usize)> = Vec::new();
    for movie in matched {
        match groups.iter_mut().find(|(first, _)| first.1 == movie.1) {
            Some((_, count)) => *count += 1,
            None => groups.push((movie, 1)),
        }
    }
    let most = groups.iter().rev().max_by_key(|(_, count)| *count);
    most.map(|(first, _)| *first)
}

fn path(row: &Row) -> &str {
    row.text("path").unwrap_or("")
}

/// 同一部电影的另一个版本。同目录的其他电影不能沿用它的资料。
fn is_same_film(row: &Row, (other, found): &Matched<'_>) -> bool {
    if found.scraper == JAVDATABASE {
        let code = |row: &Row| {
            let folder = path_name(row.text("folder_levels").unwrap_or(""));
            extract_jav_code(path_stem(path(row))).or_else(|| extract_jav_code(folder))
        };
        return code(row).is_some() && code(row) == code(other);
    }
    let year = |row: &Row| extract_year_from_name(path_stem(path(row)));
    let key = |title: &str, year: Option<i64>| {
        let key = normalize_title_key(title);
        let ending = year.map(|year| format!(" {year}")).unwrap_or_default();
        key.strip_suffix(&ending).unwrap_or(&key).to_owned()
    };
    let (own, others) = (year(row), year(other));
    if own.is_some() && others.is_some() && own != others {
        return false;
    }
    let title = key(path_name(path(row)), own);
    let same = |name: &str| title == key(name, others);
    !title.is_empty() && (same(path_name(path(other))) || same(other.text("title").unwrap_or("")))
}

/// 片名是扫描从文件名或 NFO 得来的，不是用户改的。
#[must_use]
pub fn has_scanned_title(row: &Row) -> bool {
    let title = row.text("title").unwrap_or("");
    let local = row.text("local_metadata").unwrap_or("");
    let local: Value = serde_json::from_str(local).unwrap_or_default();
    title.is_empty()
        || row.text("clean_title") == Some(title)
        || local["nfo"]["title"].as_str() == Some(title)
}

/// 只留下影片还空着的列。扫描填的标题不算用户写的，可以换。
#[must_use]
pub fn gaps(fields: &Map<String, Value>, row: &Row) -> Map<String, Value> {
    let is_empty = |column: &str| match row.get(column).map(sdk::web::to_json) {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.is_empty() || text == "[]",
        Some(number) => number == 0,
    };
    let is_gap = |key: &str| match key {
        "title" => has_scanned_title(row),
        // 扫描见到集号就先写成 `tv`。
        "tmdb_type" => true,
        "cover_remote" => is_empty("cover_remote") && is_empty("cover_local"),
        "backdrop_url" => is_empty("fanart_local"),
        _ => is_empty(key),
    };
    let fields = fields.iter().filter(|(key, _)| is_gap(key));
    fields.map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn copied(row: &Row) -> Scraped {
    let mut fields = Map::new();
    for name in COPIED {
        let value = row.get(name).map(sdk::web::to_json).unwrap_or_default();
        fields.insert(name.to_owned(), value);
    }
    for name in ["cast", "crew"] {
        let people = row
            .text(name)
            .and_then(|text| serde_json::from_str(text).ok());
        fields.insert(name.to_owned(), people.unwrap_or_else(|| json!([])));
    }
    Scraped {
        fields,
        exact: true,
        matched: false,
    }
}

impl Metadata {
    /// 目录里有影片匹配过时，给缺资料的影片补上。`None` 表示照常处理整个目录。
    pub(crate) async fn fill(&self, job: &Job<'_>, folder: &str, rows: &[Row]) -> Option<Outcome> {
        let matched = rows.iter().filter_map(|row| Some((row, Match::of(row)?)));
        let matched: Vec<_> = matched.collect();
        let usual = most_common(&matched)?;
        let mut used: Option<&Matched<'_>> = None;
        let mut missing = Vec::new();
        for row in rows {
            if Match::of(row).is_some() {
                continue;
            }
            let source = if usual.1.covers(row) {
                Some(usual)
            } else {
                matched.iter().find(|other| is_same_film(row, other))
            };
            // 一次只处理一种匹配，其余的留给下一次。
            if let Some(source) = source.filter(|(_, m)| used.is_none_or(|used| used.1 == *m)) {
                used = Some(source);
                missing.push(row);
            }
        }
        match used {
            Some((source, found)) => {
                Some(self.fill_from(job, folder, source, found, &missing).await)
            }
            // 代表影片没有匹配，说明它是另一部电影。整个目录一起刮削会盖掉别的电影。
            None => Match::of(&rows[0]).is_none().then_some(Outcome::Skipped),
        }
    }

    async fn fill_from(
        &self,
        job: &Job<'_>,
        folder: &str,
        source: &Row,
        found: &Match,
        missing: &[&Row],
    ) -> Outcome {
        let _permit = self.global.enter(job.board.limits.1).await;
        let _active = job.board.enter();
        let fetched = match self.detail_of(job, found).await {
            Ok(fetched) => fetched,
            Err(error) => return job.failed(folder, &error),
        };
        let ids: Vec<_> = missing.iter().filter_map(|row| row.id()).collect();
        let (wanted, source_id) = (ids.clone(), source.id().unwrap_or_default());
        let read = self.database.read(move |store| {
            let row = |id: &i64| stored_movie(store.connection(), *id);
            let rows: Result<Vec<_>, _> = wanted.iter().map(row).collect();
            Ok((row(&source_id)?, rows?))
        });
        let (source, rows) = match read.await {
            Ok((Some(source), rows)) => (source, rows),
            Ok(_) => return Outcome::Skipped,
            Err(error) => return Outcome::Fatal(internal(error)),
        };
        let is_fetched = fetched.is_some();
        let mut scraped = fetched.unwrap_or_else(|| copied(&source));
        // 季海报与同目录的其他集一致。
        if let Some(cover) = source.text("cover_remote").filter(|url| !url.is_empty()) {
            scraped
                .fields
                .insert("cover_remote".to_owned(), json!(cover));
        }
        if let Some(first) = missing.first() {
            let local = Local::read(first, &Clues::Folder).await;
            local.prefer(&mut scraped.fields);
        }
        let movies = rows.iter().flatten();
        let movies = movies.filter_map(|row| Some((row.id()?, gaps(&scraped.fields, row))));
        let mut write = FolderWrite {
            folder: folder.to_owned(),
            movies: movies.collect(),
            seen: seen(missing.iter().copied()),
            ..FolderWrite::default()
        };
        let season = season_of(&scraped, folder, source.integer("tmdb_season"));
        write.fields = scraped.fields;
        tracing::info!(
            folder,
            scraper = found.scraper,
            source_id = found.id,
            movies = write.movies.len(),
            "沿用已有的匹配"
        );
        let Some(season) = season.filter(|_| is_fetched) else {
            return Outcome::Write(Box::new(write));
        };
        let files: Vec<_> = missing.iter().filter_map(|row| numbered(row)).collect();
        let matched = self.match_season(job.source(), season, &files, true);
        match matched.await {
            Ok(Some(episodes)) => {
                write.episodes = episodes;
                Outcome::Write(Box::new(write))
            }
            Ok(None) => Outcome::Merge(Box::new(write), season),
            Err(error) => job.failed(folder, &error),
        }
    }

    /// 按编号取资料。条目已经不存在，或者刮削器停用了，返回 `None`。
    pub(crate) async fn detail_of(
        &self,
        job: &Job<'_>,
        found: &Match,
    ) -> Result<Option<Scraped>, crate::plugin::PluginError> {
        let scraper = found.scraper.as_str();
        if !job.scrapers.has_builtin(scraper) && !job.scrapers.has_plugin(scraper) {
            return Ok(None);
        }
        let context = Context {
            scraper,
            library: job.library(),
            bypass_cache: job.source().bypass_cache,
        };
        let detail = self.plugins.detail(context, &found.id, found.media_type());
        job.ask(plugin_of(scraper), detail).await
    }
}
