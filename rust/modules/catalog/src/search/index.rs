use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use mt_store::queries::library::{movie_titles, MovieTitles};
use mt_store::queries::QueryError;
use mt_store::readonly::ReadOnlyStore;

use super::pinyin::{Alphabet, Query, Spelling};

/// 比这更新的修改时间不可靠：同一时钟刻度内可能还有一次写入。
const SETTLED: Duration = Duration::from_secs(1);

/// 全部普通影片标题的拼音，数据库文件变化后在下一次搜索时重建。
#[derive(Debug)]
pub struct TitleIndex {
    db_path: Option<PathBuf>,
    current: Mutex<Option<Arc<Snapshot>>>,
}

#[derive(Debug)]
struct Snapshot {
    /// `None` 表示下次必须重建。
    version: Option<Version>,
    alphabet: Alphabet,
    movies: Vec<(MovieTitles, Vec<Spelling>)>,
}

/// 数据库和 WAL 的修改时间与大小；每次提交至少改变其中一项。
type Version = [Option<(SystemTime, u64)>; 2];

impl TitleIndex {
    pub fn new(db_path: Option<PathBuf>) -> Self {
        Self {
            db_path,
            current: Mutex::default(),
        }
    }

    /// 丢弃索引，下一次搜索重新读取数据库。
    pub fn clear(&self) {
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// 只由拼音命中的影片，顺序与原有搜索相同。原有搜索已经找到的不再列出。
    pub fn pinyin_hits(
        &self,
        store: &ReadOnlyStore,
        q: &str,
        media_root: &str,
    ) -> Result<Vec<i64>, QueryError> {
        let Some(query) = Query::parse(q) else {
            return Ok(Vec::new());
        };
        let snapshot = self.snapshot(store)?;
        let in_library =
            |movie: &MovieTitles| media_root.is_empty() || movie.media_root == media_root;
        let hits = snapshot.movies.iter().filter(|(movie, spellings)| {
            in_library(movie)
                && spellings
                    .iter()
                    .any(|title| snapshot.alphabet.matches(title, &query))
                && !found_by_text(movie, q)
        });
        Ok(hits.map(|(movie, _)| movie.id).collect())
    }

    fn snapshot(&self, store: &ReadOnlyStore) -> Result<Arc<Snapshot>, QueryError> {
        // 版本要在读数据之前取：读的过程中有写入时，下一次搜索会重建。
        let version = self.db_path.as_deref().and_then(version);
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(snapshot) = current.as_ref().filter(|_| version.is_some()) {
            if snapshot.version == version {
                return Ok(Arc::clone(snapshot));
            }
        }
        let snapshot = Arc::new(Snapshot::build(version, movie_titles(store.connection())?));
        *current = Some(Arc::clone(&snapshot));
        Ok(snapshot)
    }
}

impl Snapshot {
    fn build(version: Option<Version>, movies: Vec<MovieTitles>) -> Self {
        let mut alphabet = Alphabet::default();
        let movies = movies
            .into_iter()
            .map(|movie| {
                let mut spellings = Vec::new();
                for title in [&movie.title, &movie.clean_title, &movie.display_title] {
                    let spelling = alphabet.spell(title);
                    spellings.extend(spelling.filter(|spelling| !spellings.contains(spelling)));
                }
                (movie, spellings)
            })
            .collect();
        Self {
            version,
            alphabet,
            movies,
        }
    }
}

fn version(db_path: &Path) -> Option<Version> {
    let wal = PathBuf::from(format!("{}-wal", db_path.display()));
    let version = [db_path, &wal].map(|path| {
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.modified().ok()?, metadata.len()))
    });
    let settled = version.iter().flatten().all(|(modified, _)| {
        SystemTime::now()
            .duration_since(*modified)
            .is_ok_and(|age| age > SETTLED)
    });
    settled.then_some(version)
}

/// `search_movies` 的 `LIKE '%q%'`：ASCII 字母不分大小写。
fn found_by_text(movie: &MovieTitles, q: &str) -> bool {
    [
        &movie.code,
        &movie.title,
        &movie.clean_title,
        &movie.display_title,
        &movie.actress,
    ]
    .into_iter()
    .any(|text| {
        let mut windows = text.as_bytes().windows(q.len());
        windows.any(|window| window.eq_ignore_ascii_case(q.as_bytes()))
    })
}
