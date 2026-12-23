//! 刮削任务的续跑位置，以及中断时正在提交的内容有没有写进去。

use std::collections::{BTreeMap, BTreeSet};

use mt_naming::folder_season_sort_key;
use mt_naming::py::path_name;
use mt_store::queries::metadata::{
    episode_files, folder_representative, stored_movie, FolderReach,
};
use mt_store::queries::QueryError;
use mt_store::{ReadOnlyStore, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::artwork::publish_applied;
use crate::episodes::Season;
use crate::library::internal;
use crate::missing::Missing;
use crate::module::Metadata;
use crate::resolve::parent_of;
use crate::targets::{Kind, Target};
use crate::write::FolderWrite;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Counts {
    pub success: u64,
    pub failed: u64,
    pub skipped: u64,
    pub scrape_errors: u64,
}

/// 续跑位置。目录按代表影片的 id 顺序提交，所以记住最后一个 id 就够了。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Checkpoint {
    pub after: i64,
    pub counts: Counts,
    pub reasons: BTreeMap<String, u64>,
    /// 正要提交的目录。中断后用它判断哪些已经写进去了。
    pub writing: Vec<Planned>,
    /// 还没写的目录，要等前面的季都写完才算得出并季的偏移。续跑时重新刮削。
    pub waiting: BTreeSet<String>,
    /// 因为出错没有写的目录。它后面的季算不准偏移，也留给下一次。
    pub broken: BTreeSet<String>,
    pub missing: Missing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Planned {
    pub folder: String,
    /// 只写这几部影片。空的时候是整个目录。
    #[serde(default)]
    pub movies: Vec<i64>,
    /// 平铺存放的影片，按影片 ID 认。
    #[serde(default)]
    pub is_loose: bool,
    pub source: String,
    pub source_id: String,
}

/// 上次中断前已经写进去的目录和平铺的影片。
#[derive(Debug, Default)]
pub struct Recovered {
    folders: BTreeSet<String>,
    movies: BTreeSet<i64>,
}

impl Checkpoint {
    /// 前面有哪一季这次没有写成。
    pub fn is_after_broken(&self, folder: &str, season: Season) -> bool {
        let parent = parent_of(folder);
        let number = |folder: &str| folder_season_sort_key(path_name(folder));
        let earlier = |other: &String| parent_of(other) == parent && number(other) < season.number;
        !parent.is_empty() && self.broken.iter().any(earlier)
    }
}

impl Recovered {
    pub fn has(&self, target: &Target) -> bool {
        match target.kind {
            Kind::Folder => self.folders.contains(&target.folder),
            _ => target.movies.iter().any(|id| self.movies.contains(id)),
        }
    }
}

impl Planned {
    pub fn new(write: &FolderWrite) -> Self {
        let text = |key: &str| write.fields.get(key).and_then(Value::as_str).unwrap_or("");
        Self {
            folder: write.folder.clone(),
            movies: write.movies.keys().copied().collect(),
            is_loose: write.is_loose,
            source: text("scraper_source").to_owned(),
            source_id: text("source_id").to_owned(),
        }
    }

    /// 它要写的影片现在的样子，以及各自代表哪些影片。
    fn written(
        &self,
        store: &ReadOnlyStore,
        library: &str,
    ) -> Result<Vec<(Row, Vec<i64>)>, QueryError> {
        let connection = store.connection();
        if self.movies.is_empty() {
            let row = folder_representative(connection, library, &self.folder, FolderReach::Exact)?;
            let files = episode_files(connection, library, &self.folder, FolderReach::Subtree)?;
            let ids = files.iter().map(|file| file.id).collect();
            return Ok(row.map(|row| (row, ids)).into_iter().collect());
        }
        let row = |id: &i64| Ok(stored_movie(connection, *id)?.map(|row| (row, vec![*id])));
        self.movies
            .iter()
            .map(row)
            .filter_map(Result::transpose)
            .collect()
    }

    fn is_stored(&self, row: &Row) -> bool {
        let stored = |name: &str| row.text(name).unwrap_or("");
        !self.source_id.is_empty()
            && stored("scraper_source") == self.source
            && stored("source_id") == self.source_id
    }
}

impl Metadata {
    /// 上次中断时正在提交的目录：已经写进去的不再刮，也不再写。
    pub async fn recover(
        &self,
        library: &str,
        checkpoint: &mut Checkpoint,
    ) -> Result<Recovered, String> {
        let mut recovered = Recovered::default();
        for planned in std::mem::take(&mut checkpoint.writing) {
            let (root, sought) = (library.to_owned(), planned.clone());
            let read = self
                .database
                .read(move |store| sought.written(store, &root));
            let written = read.await.map_err(internal)?;
            if written.is_empty() || !written.iter().all(|(row, _)| planned.is_stored(row)) {
                continue;
            }
            for (row, movie_ids) in written {
                let cover = row.text("cover_remote").unwrap_or("");
                publish_applied(&self.platform, library, &movie_ids, cover, false).await;
            }
            checkpoint.counts.success += 1;
            if planned.is_loose {
                recovered.movies.extend(planned.movies);
            } else {
                recovered.folders.insert(planned.folder);
            }
        }
        Ok(recovered)
    }
}
