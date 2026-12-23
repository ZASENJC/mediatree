//! 刮削时 TMDB 还没有的新集，之后每天查一次，有了标题和剧照就补上。

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use mt_store::queries::metadata::untitled_episodes;
use mt_store::Row;
use sdk::DatabaseError;
use serde_json::Map;
use storage_api::args::EpisodeEntry;

use crate::episodes::{numbered, season_of, Numbered, Source};
use crate::module::Metadata;
use crate::plugin::PluginError;
use crate::scrapers::NONE;
use crate::targets::{folder_of, folder_targets, Kind, Target, ROOT};
use crate::write::{seen, FolderWrite};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// 让应用启动时的扫描和刮削先做完。
const FIRST: Duration = Duration::from_secs(10 * 60);
const RECENT_DAYS: u32 = 30;

/// 上次补查的时间只在内存里，应用重启后会再查一次。
#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    pub first: Duration,
    pub interval: Duration,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            first: FIRST,
            interval: DAY,
        }
    }
}

/// 媒体库和剧集的 TMDB 编号。
type Show = (String, i64);

/// 要补查的一集。
struct Untitled {
    row: Row,
    file: Numbered,
    /// 文件名写明的季，只用于直接放在媒体库根目录的剧集，其他的按目录判断。
    season: Option<i64>,
}

impl Untitled {
    /// 认不出集号的和平铺存放的电影（DIFF-122）不补查。`targets` 是它所在目录的。
    fn new(row: Row, targets: &[Target]) -> Option<Self> {
        let id = row.id()?;
        let target = targets.iter().find(|target| target.movies.contains(&id))?;
        let (file, season) = match &target.kind {
            Kind::Folder => (numbered(&row)?, None),
            Kind::Film => return None,
            Kind::Show { episodes, .. } => {
                let name = episodes.get(&id)?;
                ((id, name.episode.into()), name.season)
            }
        };
        Some(Self { row, file, season })
    }
}

impl Metadata {
    pub(crate) async fn recheck_daily(self: Arc<Self>) {
        tokio::time::sleep(self.recheck.first).await;
        loop {
            self.until_restored(self.recheck_episodes()).await;
            tokio::time::sleep(self.recheck.interval).await;
        }
    }

    async fn recheck_episodes(&self) {
        let shows = match self.untitled_shows().await {
            Ok(shows) => shows,
            Err(error) => {
                tracing::error!(%error, "cannot list the episodes without a title");
                return;
            }
        };
        for ((library, series), episodes) in shows {
            let found = self.recheck_show(&library, series, &episodes).await;
            let writes = match found {
                Ok(writes) => writes,
                Err(error) => {
                    tracing::warn!(library, series, %error, "没有查到新集的资料");
                    if error.reason.is_unreachable() || error.reason.is_fatal() {
                        return;
                    }
                    continue;
                }
            };
            let writes = self.untouched(writes).await.unwrap_or_default();
            match self.write_folders(&library, &writes).await {
                Ok(_) if writes.is_empty() => {}
                Ok(_) => tracing::info!(library, series, "补上了新集的资料"),
                Err(error) => tracing::warn!(library, series, %error, "新集的资料没有写入"),
            }
        }
    }

    async fn untitled_shows(&self) -> Result<BTreeMap<Show, Vec<Untitled>>, DatabaseError> {
        if !self.has_token() {
            return Ok(BTreeMap::new());
        }
        let read = self.read(|store, scrapers| {
            let mut shows: BTreeMap<Show, Vec<Untitled>> = BTreeMap::new();
            if !scrapers.has_builtin("tmdb_tv") {
                return Ok(shows);
            }
            let mut folders = HashMap::new();
            for row in untitled_episodes(store.connection(), RECENT_DAYS)? {
                if is_titled(row.text("episode_title"), row.integer("tmdb_episode")) {
                    continue;
                }
                let library = row.text("media_root").unwrap_or("").to_owned();
                let folder = folder_of(&row).to_owned();
                let targets = match folders.entry((library.clone(), folder)) {
                    Entry::Occupied(known) => known.into_mut(),
                    Entry::Vacant(new) => {
                        let settings = scrapers.library(store, &library)?;
                        let targets = if settings.enabled && settings.scraper != NONE {
                            folder_targets(store, &library, &new.key().1, &settings.scraper)?
                        } else {
                            Vec::new()
                        };
                        new.insert(targets)
                    }
                };
                if let Some(series) = row.integer("tmdb_id") {
                    let episode = Untitled::new(row, targets);
                    shows.entry((library, series)).or_default().extend(episode);
                }
            }
            shows.retain(|_, episodes| !episodes.is_empty());
            Ok(shows)
        });
        read.await.map(|(_, shows)| shows)
    }

    async fn recheck_show(
        &self,
        library: &str,
        series: i64,
        episodes: &[Untitled],
    ) -> Result<Vec<FolderWrite>, PluginError> {
        let source = |bypass_cache| Source {
            library,
            bypass_cache,
        };
        let id = series.to_string();
        let show = self.plugins.detail(source(true).context(), &id, Some("tv"));
        let Some(show) = show.await? else {
            return Ok(Vec::new());
        };
        let mut folders: BTreeMap<_, Vec<&Untitled>> = BTreeMap::new();
        for episode in episodes {
            let place = (folder_of(&episode.row), episode.season);
            folders.entry(place).or_default().push(episode);
        }
        let mut asked = BTreeSet::new();
        let mut writes = Vec::new();
        for ((folder, named), episodes) in folders {
            let stored = episodes[0].row.integer("folder_season");
            let stored = stored.filter(|_| folder != ROOT);
            let Some(mut season) = season_of(&show, folder, stored) else {
                continue;
            };
            season.number = named.unwrap_or(season.number);
            let files: Vec<_> = episodes.iter().map(|episode| episode.file).collect();
            let rows: Vec<_> = episodes.iter().map(|episode| &episode.row).collect();
            // 同一季只向 TMDB 请求一次，之后读刚更新的缓存。
            let fresh = source(asked.insert(season.number));
            let matched = self.match_season(fresh, season, &files, false).await?;
            let matched = match matched {
                Some(matched) => matched,
                None => match self.merge_target(library, folder, season).await {
                    Ok(Some(merge)) => {
                        let fresh = source(asked.insert(merge.season.number));
                        self.match_merged(fresh, merge, &files).await?
                    }
                    _ => continue,
                },
            };
            let filled = matched.into_iter().filter_map(|entry| gaps(entry, &rows));
            let episodes: Vec<_> = filled.collect();
            if !episodes.is_empty() {
                writes.push(FolderWrite {
                    folder: folder.to_owned(),
                    movies: episodes.iter().map(|e| (e.movie_id, Map::new())).collect(),
                    seen: seen(rows.iter().copied()),
                    episodes,
                    ..FolderWrite::default()
                });
            }
        }
        Ok(writes)
    }
}

/// TMDB 会提前列出整季，没有标题的集叫“第 N 集”。
fn is_titled(title: Option<&str>, episode: Option<i64>) -> bool {
    let title: String = title.unwrap_or("").split_whitespace().collect();
    let is_placeholder = episode.is_some_and(|number| {
        let names = [
            format!("第{number}集"),
            format!("第{number}话"),
            format!("Episode{number}"),
        ];
        names.contains(&title)
    });
    !title.is_empty() && !is_placeholder
}

/// 只留下真正的标题和影片还空着的内容。什么都不剩时返回 `None`，下次再查。
fn gaps(mut entry: EpisodeEntry, rows: &[&Row]) -> Option<EpisodeEntry> {
    let core = entry.write.core.as_mut()?;
    let row = rows.iter().find(|row| row.id() == Some(entry.movie_id))?;
    let is_set = |name: &str| row.text(name).is_some_and(|text| !text.is_empty());
    if !is_titled(core.episode_title.as_deref(), Some(core.tmdb_episode)) {
        core.episode_title = None;
    }
    for (name, value) in [
        ("episode_overview", &mut core.episode_overview),
        ("episode_still", &mut core.episode_still),
        ("episode_still_local", &mut core.episode_still_local),
    ] {
        if is_set(name) {
            *value = None;
        }
    }
    let left = [
        &core.episode_title,
        &core.episode_overview,
        &core.episode_still,
        &core.episode_still_local,
    ];
    let has_any = left.into_iter().flatten().any(|text| !text.is_empty());
    has_any.then_some(entry)
}

#[cfg(test)]
mod tests {
    use super::is_titled;

    // DIFF-119
    #[test]
    fn diff_119_a_placeholder_names_its_own_episode() {
        for title in ["第 5 集", "第5集", "第5话", "第 5 话", "Episode 5", "", " "] {
            assert!(!is_titled(Some(title), Some(5)), "{title}");
        }
        for title in [
            "第 6 集",
            "第 15 集",
            "第 5 集 启程",
            "大结局 第5集",
            "Episode 50",
            "5",
        ] {
            assert!(is_titled(Some(title), Some(5)), "{title}");
        }
        assert!(is_titled(Some("第 5 集"), None));
        assert!(!is_titled(None, None));
    }
}
