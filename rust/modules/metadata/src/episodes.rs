//! 把目录里的视频对应到 TMDB 的分集。

use futures_util::future::join;
use futures_util::{stream, FutureExt as _, StreamExt as _};
use mt_naming::py::{path_name, path_stem};
use mt_naming::{
    extract_episode_number, extract_episode_number_loose, folder_season_sort_key,
    infer_season_number,
};
use mt_store::pyjson::{py_json_dumps, Value};
use mt_store::queries::metadata::{episode_files, folders_below, stored_movie, EpisodeFile};
use mt_store::queries::QueryError;
use mt_store::{ReadOnlyStore, Row};
use sdk::web::Failure;
use sdk::DatabaseError;
use serde_json::json;
use storage_api::args::{EpisodeCore, EpisodeCredits, EpisodeEntry, EpisodeWrite};

use crate::artwork::fetch_still;
use crate::fields::Scraped;
use crate::module::Metadata;
use crate::plugin::{Context, PluginError};
use crate::resolve::parent_of;

const PARALLEL_EPISODES: usize = 4;

/// 某个剧集的某一季。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Season {
    pub series: i64,
    pub number: i64,
}

/// 分集的读取条件。
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub library: &'a str,
    pub bypass_cache: bool,
}

impl<'a> Source<'a> {
    fn context(self) -> Context<'a> {
        Context {
            scraper: "tmdb_tv",
            library: self.library,
            bypass_cache: self.bypass_cache,
        }
    }
}

/// 目录对应的季；结果不是 TMDB 剧集时返回 `None`。
#[must_use]
pub fn season_of(scraped: &Scraped, folder: &str, stored: Option<i64>) -> Option<Season> {
    let series = scraped.series()?;
    let seasons = scraped.seasons();
    let number = infer_season_number(path_name(folder), folder, Some(&seasons), stored)?;
    Some(Season { series, number })
}

/// 本地的一季在 TMDB 上接在 `season` 的第 `offset` 集之后。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Merge {
    pub season: Season,
    pub offset: i64,
}

impl Metadata {
    /// 匹配一季的分集，并补上各集自己的演职员。
    ///
    /// `None` 表示 TMDB 没有这一季，可能并在前面某一季里。出错时不能这样推断（DIFF-108）。
    pub async fn match_season(
        &self,
        source: Source<'_>,
        season: Season,
        files: &[EpisodeFile],
    ) -> Result<Option<Vec<EpisodeEntry>>, PluginError> {
        let listed = self.episode_list(source, season).await?;
        if listed.is_empty() && season.number > 0 {
            return Ok(None);
        }
        let matched = self.match_files(source, season, 0, &listed, files, true);
        Ok(Some(matched.await))
    }

    /// 匹配并进前面某一季的分集，演职员用整部剧的。
    pub async fn match_merged(
        &self,
        source: Source<'_>,
        merge: Merge,
        files: &[EpisodeFile],
    ) -> Result<Vec<EpisodeEntry>, PluginError> {
        let Merge { season, offset } = merge;
        let listed = self.episode_list(source, season).await?;
        let matched = self.match_files(source, season, offset, &listed, files, false);
        Ok(matched.await)
    }

    /// 匹配用户选中的影片。TMDB 没有这一季时，按库里前面各季推算它并在哪里。
    ///
    /// 出错时什么都不写：整体替换会清掉原来的分集资料。
    pub async fn match_now(
        &self,
        source: Source<'_>,
        folder: &str,
        season: Season,
        files: &[EpisodeFile],
    ) -> Result<Vec<EpisodeEntry>, Failure> {
        let failed = |error: PluginError| {
            Failure::text(400, format!("没有取到分集资料，保留了原来的内容：{error}"))
        };
        if let Some(matched) = self
            .match_season(source, season, files)
            .await
            .map_err(failed)?
        {
            return Ok(matched);
        }
        match self.merge_target(source.library, folder, season).await? {
            Some(merge) => self
                .match_merged(source, merge, files)
                .await
                .map_err(failed),
            None => Ok(Vec::new()),
        }
    }

    /// 目录里的视频。读不到时按没有处理，不影响影片本身的资料。
    pub async fn files(&self, library: &str, folder: &str) -> Vec<EpisodeFile> {
        let (library, name) = (library.to_owned(), folder.to_owned());
        let read = self
            .database
            .read(move |store| episode_files(store.connection(), &library, &name));
        read.await.unwrap_or_else(|error| {
            tracing::warn!(folder, %error, "cannot list the episodes of a folder");
            Vec::new()
        })
    }

    /// 按前面各季已匹配到的位置，推算这一季并在哪里。前面的季要先写进数据库。
    pub async fn merge_target(
        &self,
        library: &str,
        folder: &str,
        season: Season,
    ) -> Result<Option<Merge>, DatabaseError> {
        let parent = parent_of(folder).to_owned();
        if parent.is_empty() {
            return Ok(None);
        }
        let library = library.to_owned();
        self.database
            .read(move |store| {
                let mut siblings = folders_below(store.connection(), &library, &parent)?;
                siblings.retain(|sibling| parent_of(sibling) == parent);
                let number = |folder: &str| folder_season_sort_key(path_name(folder));
                siblings.retain(|sibling| number(sibling) < season.number);
                siblings.sort_by_key(|sibling| number(sibling));
                let mut before = Vec::new();
                for sibling in &siblings {
                    before.extend(last_episode(store, &library, sibling)?);
                }
                Ok(merge_after(&before).map(|(number, offset)| Merge {
                    season: Season { number, ..season },
                    offset,
                }))
            })
            .await
    }

    /// 一季的全部分集，TMDB 没有这一季时为空。
    async fn episode_list(
        &self,
        source: Source<'_>,
        season: Season,
    ) -> Result<Vec<Value>, PluginError> {
        let args = json!({ "series_id": season.series, "season_num": season.number });
        let found = self
            .plugins
            .extras(source.context(), "season", args)
            .await?;
        Ok(
            match found.as_ref().and_then(|found| member(found, "episodes")) {
                Some(Value::Array(episodes)) => episodes.clone(),
                _ => Vec::new(),
            },
        )
    }

    async fn match_files(
        &self,
        source: Source<'_>,
        season: Season,
        offset: i64,
        listed: &[Value],
        files: &[EpisodeFile],
        credits: bool,
    ) -> Vec<EpisodeEntry> {
        let mut matched = Vec::new();
        for file in files {
            let Some(number) = episode_number(&file.path) else {
                continue;
            };
            let number = number + offset;
            let is_it = |episode: &&Value| matches!(member(episode, "episode_number"), Some(Value::Int(n)) if *n == number);
            if let Some(episode) = listed.iter().find(is_it) {
                let entry = self.episode_entry(source, season, file.id, number, episode, credits);
                matched.push(entry.boxed());
            }
        }
        let entries = stream::iter(matched).buffered(PARALLEL_EPISODES);
        entries.collect().await
    }

    async fn episode_entry(
        &self,
        source: Source<'_>,
        season: Season,
        movie_id: i64,
        number: i64,
        episode: &Value,
        credits: bool,
    ) -> EpisodeEntry {
        let still = async {
            let url = text(episode, "still_path").filter(|url| !url.is_empty())?;
            fetch_still(&self.platform, url).await
        };
        let credits = async {
            if credits {
                self.episode_credits(source, season, number).await
            } else {
                None
            }
        };
        let (still, credits) = join(still, credits).await;
        let owned = |key: &str| text(episode, key).map(str::to_owned);
        let core = EpisodeCore {
            tmdb_id: season.series,
            tmdb_season: season.number,
            tmdb_episode: number,
            episode_title: owned("name"),
            episode_overview: owned("overview"),
            episode_still: owned("still_path"),
            episode_still_local: still,
        };
        EpisodeEntry {
            movie_id,
            write: EpisodeWrite {
                core: Some(core),
                credits,
            },
        }
    }

    /// 单集的演职员。没有或取不到时保留整部剧的。
    pub async fn episode_credits(
        &self,
        source: Source<'_>,
        season: Season,
        episode: i64,
    ) -> Option<EpisodeCredits> {
        let args = json!({
            "series_id": season.series,
            "season_num": season.number,
            "ep_num": episode,
        });
        let context = source.context();
        let found = self.plugins.extras(context, "episode", args).await.ok()??;
        let people = |key: &str| match member(&found, key) {
            Some(list @ Value::Array(people)) if !people.is_empty() => Some(py_json_dumps(list)),
            _ => None,
        };
        let (cast, crew) = (people("cast"), people("crew"));
        if cast.is_none() && crew.is_none() {
            return None;
        }
        let or_empty = |people: Option<String>| people.unwrap_or_else(|| "[]".to_owned());
        Some(EpisodeCredits {
            cast: or_empty(cast),
            crew: or_empty(crew),
        })
    }
}

/// 一季的文件匹配到的 TMDB 季号，和其中最大的集号。
fn last_episode(
    store: &ReadOnlyStore,
    library: &str,
    folder: &str,
) -> Result<Option<(i64, i64)>, QueryError> {
    let connection = store.connection();
    let mut last: Option<(i64, i64)> = None;
    for file in episode_files(connection, library, folder)? {
        let Some(row) = stored_movie(connection, file.id)? else {
            continue;
        };
        let (Some(season), Some(episode)) =
            (row.integer("tmdb_season"), row.integer("tmdb_episode"))
        else {
            continue;
        };
        let (first, highest) = last.unwrap_or((season, episode));
        if season == first {
            last = Some((first, highest.max(episode)));
        }
    }
    Ok(last)
}

/// 前面各季依次是 `(TMDB 季号, 最大集号)`，返回接在哪一季的第几集之后。
///
/// 每一季的长度取最大集号而不是文件数，缺集和重复的版本才不会让集号错位（DIFF-107）。
fn merge_after(before: &[(i64, i64)]) -> Option<(i64, i64)> {
    let (&(target, first), rest) = before.split_first()?;
    let offset = rest.iter().fold(first, |offset, &(season, last)| {
        if season == target {
            // 也并进了这一季，它的集号已经包含偏移。
            offset.max(last)
        } else {
            offset + last
        }
    });
    (offset > 0).then_some((target, offset))
}

/// 影片行对应的分集文件。
#[must_use]
pub fn episode_file(row: &Row) -> EpisodeFile {
    let text = |name: &str| row.text(name).map(str::to_owned);
    EpisodeFile {
        id: row.id().unwrap_or_default(),
        path: text("path").unwrap_or_default(),
        code: text("code"),
    }
}

/// 文件名里的集号。
#[must_use]
pub fn episode_number(path: &str) -> Option<i64> {
    let stem = path_stem(path);
    extract_episode_number(stem)
        .or_else(|| extract_episode_number_loose(stem))
        .map(i64::from)
}

fn member<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, v)| v),
        _ => None,
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    member(value, key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::episode_number;

    #[test]
    fn episode_numbers_match_python() {
        let golden = include_str!("../../../../fixtures/golden/tmdb/tmdb.season_merge.json");
        let golden: serde_json::Value = serde_json::from_str(golden).unwrap();
        for case in golden["episode_number_regex_cases"].as_array().unwrap() {
            let found = episode_number(case["input"].as_str().unwrap());
            assert_eq!(serde_json::json!(found), case["effective"], "{case}");
        }
    }
}
