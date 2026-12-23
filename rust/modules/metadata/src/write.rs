//! 把刮削结果交给 storaged。联网的事在这之前都已做完，持有租约时只写库。

use std::collections::BTreeMap;
use std::time::Duration;

use mt_store::queries::metadata::stored_movie;
use mt_store::Row;
use sdk::{DatabaseError, Lease, StorageClient, StorageError};
use serde::Deserialize;
use serde_json::{Map, Value};
use storage_api::args::{
    ApplyMovie, ApplyScraped, EpisodeEntry, JavdbCache, MarkPendingReview, MatchEpisodes,
};
use storage_api::{BatchEntry, CmdResponse, CommandName, Scope};

use crate::artwork::publish_applied;
use crate::episodes::Numbered;
use crate::module::Metadata;

/// 等扫描或其他写入让出媒体库的时间。
const LEASE_WAIT: Duration = Duration::from_secs(60);

/// 一个事务里最多写多少部影片。storaged 的请求有大小上限，长篇剧集一次写不下。
const BATCH_ENTRIES: usize = 300;

/// 写入一个目录及其子目录的内容，在一个事务里完成。
#[derive(Debug, Clone, Default)]
pub struct FolderWrite {
    pub folder: String,
    pub fields: Map<String, Value>,
    /// 平铺存放的一部影片，`movies` 里只有它。
    pub is_loose: bool,
    /// 只写这几部影片，各有自己的内容。空的时候写整个目录和它的子目录。
    pub movies: BTreeMap<i64, Map<String, Value>>,
    pub replace: bool,
    /// 只写 `fields` 里有的列。
    pub provided_only: bool,
    pub javdb_cache: Option<JavdbCache>,
    pub episodes: Vec<EpisodeEntry>,
    pub review: Option<String>,
    /// 决定写入时，影片各匹配到哪里。写之前变了的，是用户自己刚匹配过，以用户的为准。
    pub seen: Vec<(i64, Identity)>,
}

/// 影片匹配到的来源、编号和 TMDB ID。
pub type Identity = (Option<String>, Option<String>, Option<i64>);

#[must_use]
pub fn identity(row: &Row) -> Identity {
    let text = |name: &str| row.text(name).map(str::to_owned);
    (
        text("scraper_source"),
        text("source_id"),
        row.integer("tmdb_id"),
    )
}

/// 决定写入时要记下的 [`FolderWrite::seen`]。
pub fn seen<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Vec<(i64, Identity)> {
    let rows = rows.into_iter();
    rows.filter_map(|row| Some((row.id()?, identity(row))))
        .collect()
}

/// 实际写入的影片。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Written {
    #[serde(default)]
    pub updated: i64,
    #[serde(default)]
    pub movie_ids: Vec<i64>,
}

/// 被 storaged 拒绝的写入；其余错误说明 storaged 或租约出了问题，重试才有意义。
pub type FolderResult = Result<Written, String>;

impl FolderWrite {
    fn entries(&self, lease: &Lease, library: &str) -> Result<Vec<BatchEntry>, StorageError> {
        if !self.movies.is_empty() {
            let movies = self.movies.iter();
            let entries = movies.map(|(id, fields)| self.movie_entry(library, *id, fields));
            return entries.collect();
        }
        let (media_root, folder_levels) = (library.to_owned(), self.folder.clone());
        let apply = ApplyScraped {
            media_root: media_root.clone(),
            folder_levels: folder_levels.clone(),
            fields: self.fields.clone(),
            replace: self.replace,
            provided_only: self.provided_only,
            javdb_cache: self.javdb_cache.clone(),
        };
        let mut entries = vec![lease.entry(CommandName::MetadataApplyScraped.as_str(), apply)?];
        if !self.episodes.is_empty() {
            entries.push(episodes_entry(
                lease,
                library,
                &self.folder,
                &self.episodes,
            )?);
        }
        if let Some(review) = &self.review {
            let mark = MarkPendingReview {
                media_root,
                folder_levels,
                review_json: review.clone(),
            };
            entries.push(lease.entry(CommandName::MetadataMarkPendingReview.as_str(), mark)?);
        }
        Ok(entries)
    }

    /// 它要写的那些影片的集号。
    pub fn own(&self, mut files: Vec<Numbered>) -> Vec<Numbered> {
        files.retain(|(id, _)| self.movies.is_empty() || self.movies.contains_key(id));
        files
    }

    fn movie_entry(
        &self,
        library: &str,
        movie_id: i64,
        fields: &Map<String, Value>,
    ) -> Result<BatchEntry, StorageError> {
        let episode = self
            .episodes
            .iter()
            .find(|entry| entry.movie_id == movie_id);
        let apply = ApplyMovie {
            movie_id,
            media_root: library.to_owned(),
            fields: fields.clone(),
            replace: self.replace,
            episode: episode.map(|entry| entry.write.clone()),
            // 整个换掉时，以前留下的待确认内容也一并清掉。
            review: (self.replace || self.review.is_some()).then(|| self.review.clone()),
            javdb_cache: self.javdb_cache.clone(),
        };
        // 按影片 ID 写的命令不接受租约。
        StorageClient::entry(CommandName::MetadataApplyMovie.as_str(), apply)
    }

    /// 写进去的影片各用哪张封面。空字符串表示不换。
    fn covers(&self, written: &Written) -> Vec<(&str, Vec<i64>)> {
        fn cover(fields: &Map<String, Value>) -> &str {
            fields
                .get("cover_remote")
                .and_then(Value::as_str)
                .unwrap_or("")
        }
        if self.movies.is_empty() {
            return vec![(cover(&self.fields), written.movie_ids.clone())];
        }
        let mut covers: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (id, fields) in &self.movies {
            covers.entry(cover(fields)).or_default().push(*id);
        }
        covers.into_iter().collect()
    }
}

fn episodes_entry(
    lease: &Lease,
    library: &str,
    folder: &str,
    episodes: &[EpisodeEntry],
) -> Result<BatchEntry, StorageError> {
    let args = MatchEpisodes {
        media_root: library.to_owned(),
        folder_levels: folder.to_owned(),
        episodes: episodes.to_vec(),
    };
    lease.entry(CommandName::MetadataMatchEpisodes.as_str(), args)
}

/// 媒体库的租约范围。
pub fn library_scope(library: &str) -> Result<Scope, StorageError> {
    Scope::library(library).map_err(|error| StorageError::Rejected {
        status: 400,
        code: "invalid_arguments".to_owned(),
        message: error.to_string(),
    })
}

fn written(response: Option<&CmdResponse>) -> Written {
    response
        .and_then(|response| serde_json::from_value(response.result.clone()).ok())
        .unwrap_or_default()
}

/// 只是这一条写不进去，换别的内容可以。5xx 是 storaged 自己的问题，例如磁盘已满。
pub fn is_refused(error: &StorageError) -> bool {
    matches!(error, StorageError::Rejected { status, .. } if *status < 500) && !error.is_transient()
}

impl Metadata {
    /// 去掉决定写入之后，用户自己匹配过其中影片的目录。
    pub async fn untouched(
        &self,
        writes: Vec<FolderWrite>,
    ) -> Result<Vec<FolderWrite>, DatabaseError> {
        let read = self.database.read(move |store| {
            let mut untouched = Vec::with_capacity(writes.len());
            for write in writes {
                let mut is_same = true;
                for (id, seen) in &write.seen {
                    let row = stored_movie(store.connection(), *id)?;
                    is_same &= row.is_none_or(|row| identity(&row) == *seen);
                }
                if is_same {
                    untouched.push(write);
                } else {
                    tracing::info!(folder = write.folder, "用户刚刚匹配过，不再写入");
                }
            }
            Ok(untouched)
        });
        read.await
    }

    /// 一起写入所有目录。有目录被拒绝时改为逐个写，不连累其他目录。
    ///
    /// 写入后通知 artwork 下载封面。结果与 `writes` 一一对应。
    pub async fn write_folders(
        &self,
        library: &str,
        writes: &[FolderWrite],
    ) -> Result<Vec<FolderResult>, StorageError> {
        if writes.is_empty() {
            return Ok(Vec::new());
        }
        let scope = library_scope(library)?;
        let storage = self.platform.storage();
        let results = storage
            .with_lease(&scope, LEASE_WAIT, |lease| async move {
                match write_all(&lease, library, writes).await {
                    Err(error) if is_refused(&error) => {}
                    outcome => return outcome,
                }
                let mut results = Vec::with_capacity(writes.len());
                for write in writes {
                    results.push(match write_all(&lease, library, std::slice::from_ref(write)).await {
                        Ok(mut done) => done.remove(0),
                        Err(error) if is_refused(&error) => {
                            tracing::warn!(library, folder = write.folder, %error, "刮削结果没有写入");
                            Err("刮削结果不符合要求，没有写入".to_owned())
                        }
                        Err(error) => return Err(error),
                    });
                }
                Ok(results)
            })
            .await?;
        for (write, result) in writes.iter().zip(&results) {
            if let Ok(written) = result {
                for (cover, movies) in write.covers(written) {
                    publish_applied(&self.platform, library, &movies, cover, write.replace).await;
                }
            }
        }
        Ok(results)
    }
}

async fn write_all(
    lease: &Lease,
    library: &str,
    writes: &[FolderWrite],
) -> Result<Vec<FolderResult>, StorageError> {
    let mut batch = Vec::new();
    let mut positions = Vec::with_capacity(writes.len());
    let mut responses = Vec::new();
    for write in writes {
        positions.push(responses.len() + batch.len());
        for entry in write.entries(lease, library)? {
            // 按影片写的互不相关，可以分成几个事务；按目录写的几条要在一起。
            if batch.len() >= BATCH_ENTRIES && !write.movies.is_empty() {
                responses.extend(lease.batch(std::mem::take(&mut batch)).await?);
            }
            batch.push(entry);
        }
    }
    responses.extend(lease.batch(batch).await?);
    let applied = positions
        .into_iter()
        .map(|at| Ok(written(responses.get(at))));
    Ok(applied.collect())
}
