//! 平铺存放的电影和媒体库根目录里的剧集：各自搜索，只按影片 ID 写自己的（DIFF-122）。

use std::collections::BTreeMap;
use std::path::Path;
use std::pin::pin;

use futures_util::{stream, FutureExt as _, StreamExt as _};
use mt_naming::py::{path_name, path_stem};
use mt_naming::{infer_season_number, is_same_film};
use mt_store::Row;
use sdk::web::Failure;
use serde_json::Value;
use storage_api::args::EpisodeEntry;

use crate::episodes::{merge_after, no_episodes, Merge, Season, Source};
use crate::fields::Scraped;
use crate::fill::{gaps, has_scanned_title, most_common, Match};
use crate::gate::bounded;
use crate::library::{Job, Outcome};
use crate::manual::refused;
use crate::module::Metadata;
use crate::plugin::PluginError;
use crate::resolve::{Clues, Found, Subject};
use crate::scrapers::{Library, Scrapers};
use crate::targets::{folder_of, Kind, Target, ROOT};
use crate::write::{seen, FolderWrite};

/// 一次提交的目标数。手动重刮很大的目录时，已经刮到的先写进去。
const COMMIT_TARGETS: usize = 16;

pub const NOT_WRITTEN: &str = "刮削结果没有写入，请稍后再试";

/// 手动重新刮削写了什么。
#[derive(Debug, Default)]
pub struct Rescraped {
    pub movies: usize,
    pub step: String,
    pub title: String,
}

/// 目录里与影片不同名的图不是它自己的封面。
fn without_folder_cover(row: &Row, library: &str) -> Row {
    let mut row = row.clone();
    let cover = row.text("cover_local").unwrap_or("");
    let own = path_stem(row.text("path").unwrap_or(""));
    if Path::new(cover).starts_with(library) && !path_name(cover).starts_with(own) {
        row.take("cover_local");
    }
    row
}

/// 已有的匹配是影片自己的，不是以前按目录写的。
///
/// 旧版把目录里的影片全部写成同一部，所以同目录的另一部电影也匹配到同一个条目时不能信。
pub fn owns_match(row: &Row, siblings: &[Row], scraper: &str) -> bool {
    let matched = |row: &Row| {
        let source_id = row.text("source_id").map(str::to_owned);
        (source_id, row.integer("tmdb_id"))
    };
    let file = |row: &Row| path_name(row.text("path").unwrap_or("")).to_owned();
    let (own, name) = (matched(row), file(row));
    let is_wrong =
        |other: &Row| matched(other) == own && !is_same_film(&name, &file(other), scraper);
    folder_of(row) == ROOT || !siblings.iter().any(is_wrong)
}

/// 一次搜索涉及的影片。
#[derive(Debug, Clone)]
pub(crate) struct Group<'a> {
    pub target: &'a Target,
    /// `target` 里的全部影片。
    pub rows: Vec<&'a Row>,
    /// 要写的影片。
    pub wanted: Vec<&'a Row>,
}

impl Group<'_> {
    pub fn clues(&self, has_codes: bool, trusts_match: bool) -> Clues {
        match &self.target.kind {
            Kind::Folder => Clues::Folder,
            Kind::Film => Clues::File {
                has_codes,
                trusts_match,
            },
            Kind::Show {
                title,
                episodes,
                fills_library,
            } => Clues::Show {
                title: title.clone(),
                episodes: episodes.len(),
                fills_library: *fills_library,
            },
        }
    }
}

/// 一季在 TMDB 上的最后一集。它已经并进别的季时，从匹配过的影片看出偏移。
fn last_episode(files: &[(&Row, i64)], season: Season) -> (i64, i64) {
    let highest = files.iter().map(|(_, episode)| *episode).max();
    let merged = files.iter().find_map(|(row, episode)| {
        row.integer("tmdb_id").filter(|id| *id == season.series)?;
        let number = row.integer("tmdb_season")?;
        let offset = row.integer("tmdb_episode")? - episode;
        (number != season.number).then_some((number, offset))
    });
    let (number, offset) = merged.unwrap_or((season.number, 0));
    (number, offset + highest.unwrap_or(0))
}

impl Metadata {
    /// 按文件名里的季和集号匹配一部剧的分集。TMDB 没有的季接在前面的季之后（DIFF-107）。
    pub(crate) async fn match_show(
        &self,
        source: Source<'_>,
        scraped: &Scraped,
        group: &Group<'_>,
    ) -> Result<Vec<EpisodeEntry>, PluginError> {
        let (Some(series), Kind::Show { episodes, .. }) = (scraped.series(), &group.target.kind)
        else {
            return Ok(Vec::new());
        };
        let usual = infer_season_number("", "", Some(&scraped.seasons()), None).unwrap_or(1);
        let mut seasons: BTreeMap<i64, Vec<(&Row, i64)>> = BTreeMap::new();
        for row in &group.rows {
            if let Some(name) = row.id().and_then(|id| episodes.get(&id)) {
                let files = seasons.entry(name.season.unwrap_or(usual)).or_default();
                files.push((row, name.episode.into()));
            }
        }
        let is_wanted = |id: &i64| group.wanted.iter().any(|row| row.id() == Some(*id));
        let (mut matched, mut before) = (Vec::new(), Vec::new());
        for (number, files) in seasons {
            let season = Season { series, number };
            let mut last = last_episode(&files, season);
            let numbered = files
                .iter()
                .filter_map(|(row, episode)| Some((row.id()?, *episode)));
            let numbered: Vec<_> = numbered.filter(|(id, _)| is_wanted(id)).collect();
            if !numbered.is_empty() {
                if let Some(found) = self.match_season(source, season, &numbered, true).await? {
                    matched.extend(found);
                } else if let Some((target, offset)) = merge_after(&before) {
                    let merge = Merge {
                        season: Season {
                            number: target,
                            ..season
                        },
                        offset,
                    };
                    matched.extend(self.match_merged(source, merge, &numbered).await?);
                    let highest = files.iter().map(|(_, episode)| *episode).max();
                    last = (target, offset + highest.unwrap_or(0));
                }
            }
            if number > 0 {
                before.push(last);
            }
        }
        Ok(matched)
    }

    pub(crate) async fn scrape_loose(
        &self,
        job: &Job<'_>,
        target: &Target,
        rows: &[Row],
    ) -> Outcome {
        // 匹配过的和用户改过片名的都不动。
        let wanted = |row: &&Row| Match::of(row).is_none() && has_scanned_title(row);
        let group = Group {
            target,
            rows: rows.iter().collect(),
            wanted: rows.iter().filter(wanted).collect(),
        };
        let Some(first) = group.wanted.first() else {
            return Outcome::Skipped;
        };
        let subject = Subject::new(first, &group.clues(job.has_codes, true)).await;
        if subject.local.is_offline(first) || job.board.is_missing(job.search_of(&subject)) {
            return Outcome::Skipped;
        }
        let _permit = self.global.enter(job.board.limits.1).await;
        let _active = job.board.enter();
        let found = match self.found_for(job, rows, &subject).await {
            Ok(found) => found,
            Err(outcome) => return outcome,
        };
        let write = self.loose_write(job.source(), &group, &subject, found, false);
        match write.await {
            Ok(write) => Outcome::Write(Box::new(write)),
            Err(error) => job.failed(&subject.search_name, &error),
        }
    }

    /// 后来加入的集沿用这部剧已有的匹配，用户改过的才不会变回去。都没有匹配过时去搜索。
    async fn found_for(
        &self,
        job: &Job<'_>,
        rows: &[Row],
        subject: &Subject,
    ) -> Result<Found, Outcome> {
        let known = rows.iter().filter_map(|row| Some((row, Match::of(row)?)));
        let known: Vec<_> = known.collect();
        if let Some((_, known)) = most_common(&known) {
            let detail = self.detail_of(job, known).await;
            let detail = detail.map_err(|error| job.failed(&subject.search_name, &error))?;
            if let Some(scraped) = detail {
                return Ok(Found {
                    step: scraped.source().to_owned(),
                    scraped,
                    review: None,
                });
            }
        }
        if subject.is_unnamed() {
            tracing::info!(movie = %subject.movie["path"], "文件名里没有片名，没有刮削");
            return Err(Outcome::NotFound);
        }
        self.search(job, subject).await
    }

    /// 补上分集资料，得到要写的内容。`replace` 时覆盖原来的，否则只补空缺。
    async fn loose_write(
        &self,
        source: Source<'_>,
        group: &Group<'_>,
        subject: &Subject,
        found: Found,
        replace: bool,
    ) -> Result<FolderWrite, PluginError> {
        let Found {
            step,
            scraped,
            review,
        } = found;
        let episodes = self.match_show(source, &scraped, group).await?;
        tracing::info!(
            folder = group.target.folder,
            search_name = subject.search_name,
            movies = group.wanted.len(),
            step,
            source_id = scraped.source_id(),
            title = scraped.title(),
            pending_review = review.is_some(),
            "刮削到结果"
        );
        let fields = |row: &Row| {
            if replace {
                scraped.fields.clone()
            } else {
                gaps(&scraped.fields, &without_folder_cover(row, source.library))
            }
        };
        let wanted = group.wanted.iter();
        Ok(FolderWrite {
            folder: group.target.folder.clone(),
            javdb_cache: scraped.javdb_cache(&subject.code),
            movies: wanted
                .filter_map(|row| Some((row.id()?, fields(row))))
                .collect(),
            episodes,
            replace,
            is_loose: true,
            review,
            seen: seen(group.wanted.iter().copied()),
            fields: scraped.fields,
            ..FolderWrite::default()
        })
    }

    /// 用户要求重新刮削的平铺目录，`rows` 是目录里的全部影片。
    pub(crate) async fn rescrape_loose(
        &self,
        library: &str,
        scrapers: &Scrapers,
        settings: &Library,
        targets: &[Target],
        rows: &[Row],
    ) -> Result<Rescraped, Failure> {
        let config = self.platform.config().snapshot();
        let parallel = bounded(config.get("scrape_concurrency_per_library"), 4);
        let mut work = Vec::with_capacity(targets.len());
        for target in targets {
            let own = |row: &&Row| row.id().is_some_and(|id| target.movies.contains(&id));
            let own: Vec<_> = rows.iter().filter(own).collect();
            if !own.is_empty() {
                let group = Group {
                    target,
                    rows: own.clone(),
                    wanted: own,
                };
                let scraped = self.rescrape_group(library, scrapers, settings, group, rows);
                work.push(scraped.boxed());
            }
        }
        let scraped = stream::iter(work).buffered(parallel);
        let mut scraped = pin!(scraped.chunks(COMMIT_TARGETS));
        let (mut done, mut failure) = (Rescraped::default(), None);
        while let Some(chunk) = scraped.next().await {
            let mut writes = Vec::with_capacity(chunk.len());
            for result in chunk {
                match result {
                    Ok((write, step)) => {
                        if done.step.is_empty() {
                            let title = write.fields.get("title").and_then(Value::as_str);
                            done.title = title.unwrap_or("").to_owned();
                            done.step = step;
                        }
                        writes.push(write);
                    }
                    Err(error) => failure = failure.or(Some(error)),
                }
            }
            let results = self.write_folders(library, &writes).await?;
            let written = writes.iter().zip(&results);
            let written = written.filter(|(_, result)| result.is_ok());
            done.movies += written.map(|(write, _)| write.movies.len()).sum::<usize>();
        }
        if done.movies == 0 {
            return Err(failure.unwrap_or_else(|| refused(NOT_WRITTEN)));
        }
        Ok(done)
    }

    /// 返回要写的内容，和给出结果的那一步。
    async fn rescrape_group(
        &self,
        library: &str,
        scrapers: &Scrapers,
        settings: &Library,
        group: Group<'_>,
        siblings: &[Row],
    ) -> Result<(FolderWrite, String), Failure> {
        let config = self.platform.config().snapshot();
        let global = bounded(config.get("scrape_global_concurrency"), 8);
        let _permit = self.global.enter(global).await;
        let first = group.wanted[0];
        let trusts_match = owns_match(first, siblings, &settings.scraper);
        let clues = group.clues(scrapers.uses_codes(settings), trusts_match);
        let subject = Subject::new(first, &clues).await;
        let found = self.rescrape(&subject, library, scrapers, settings).await?;
        let step = found.step.clone();
        let source = Source {
            library,
            bypass_cache: true,
        };
        let write = self.loose_write(source, &group, &subject, found, true);
        Ok((write.await.map_err(no_episodes)?, step))
    }
}
