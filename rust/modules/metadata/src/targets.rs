//! 整库刮削要看哪些目录和影片。

use std::collections::{BTreeMap, HashMap};

use mt_naming::py::path_name;
use mt_naming::{
    episode_names, has_complete_scraped_data, is_loose_folder, library_title, normalize_title_key,
    EpisodeName, ScrapedColumns,
};
use mt_store::queries::metadata::{episode_files, scrape_targets, stored_movie, FolderReach};
use mt_store::queries::QueryError;
use mt_store::sql::is_library_root;
use mt_store::{ReadOnlyStore, Row};

/// 一次读入的影片数。几万部一起读会超出模块的内存限额，所以每页只留下按目录汇总的结果。
const PAGE: i64 = 1000;
/// 扫描给媒体库根目录写的目录名。
pub const ROOT: &str = ".";

/// 一起刮削的影片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub folder: String,
    /// 从小到大，第一部代表其他的。
    pub movies: Vec<i64>,
    /// 每一部都刮削完整。
    pub is_complete: bool,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// 直接在一个目录里的正片，是同一部作品。
    Folder,
    /// 平铺存放的一部电影（DIFF-122）。
    Film,
    /// 直接放在媒体库根目录的一部剧。`title` 可能为空。
    Show {
        title: String,
        episodes: BTreeMap<i64, EpisodeName>,
        /// 根目录里只有这一部，媒体库就是这部剧的目录。
        fills_library: bool,
    },
}

/// 标题、封面和来源编号都有了。
#[must_use]
pub fn is_complete(row: &Row) -> bool {
    has_complete_scraped_data(&ScrapedColumns {
        title: row.text("title"),
        cover_local: row.text("cover_local"),
        cover_remote: row.text("cover_remote"),
        tmdb_id: row.integer("tmdb_id"),
        source_id: row.text("source_id"),
        bangumi_id: row.text("bangumi_id"),
        javdb_id: row.text("javdb_id"),
        javdb_url: row.text("javdb_url"),
    })
}

impl Target {
    /// 最小的影片 id，目标按它排序。
    #[must_use]
    pub fn id(&self) -> i64 {
        self.movies[0]
    }

    /// 按影片写，不按目录写。
    #[must_use]
    pub fn is_loose(&self) -> bool {
        self.kind != Kind::Folder
    }

    /// 读入影片，已经删除或移走的除外。
    pub fn read(&self, store: &ReadOnlyStore) -> Result<Vec<Row>, QueryError> {
        let mut rows = read_movies(store, &self.movies)?;
        rows.retain(|row| folder_of(row) == self.folder);
        Ok(rows)
    }
}

/// 平铺的目录里，刮削 `target` 要看的影片：电影要看同目录的其他电影，才知道已有的匹配
/// 是不是它自己的。
pub fn read_with_siblings(
    store: &ReadOnlyStore,
    target: &Target,
    targets: &[Target],
) -> Result<Vec<Row>, QueryError> {
    if target.folder == ROOT {
        return target.read(store);
    }
    let rows: Result<Vec<_>, _> = targets.iter().map(|target| target.read(store)).collect();
    Ok(rows?.concat())
}

/// 影片所在的目录。根目录有三种写法，统一成一种。
#[must_use]
pub fn folder_of(row: &Row) -> &str {
    let folder = row.text("folder_levels");
    folder.filter(|_| !is_library_root(folder)).unwrap_or(ROOT)
}

/// 读入影片，不带刮削用不到的大段内容。
fn read_movies(store: &ReadOnlyStore, ids: &[i64]) -> Result<Vec<Row>, QueryError> {
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.extend(stored_movie(store.connection(), *id)?.map(|mut row| {
            for large in ["scraper_raw", "overview", "cast", "crew"] {
                row.take(large);
            }
            row
        }));
    }
    Ok(rows)
}

/// 目录里的一部正片。
struct File {
    id: i64,
    name: String,
    is_complete: bool,
}

fn target(folder: &str, files: &[File], kind: Kind) -> Target {
    Target {
        folder: folder.to_owned(),
        movies: files.iter().map(|file| file.id).collect(),
        is_complete: files.iter().all(|file| file.is_complete),
        kind,
    }
}

/// 直接在一个目录里的正片分成几个目标。
fn split(library: &str, scraper: &str, folder: &str, files: Vec<File>) -> Vec<Target> {
    let names: Vec<_> = files.iter().map(|file| file.name.as_str()).collect();
    if !is_loose_folder(folder, &names, scraper) {
        return vec![target(folder, &files, Kind::Folder)];
    }
    // 其他平铺的目录里没有剧集。
    let episodes = if folder == ROOT {
        episode_names(&names, scraper)
    } else {
        names.iter().map(|_| None).collect()
    };
    let mut targets = Vec::new();
    let mut shows: BTreeMap<String, Vec<(File, EpisodeName)>> = BTreeMap::new();
    for (file, episode) in files.into_iter().zip(episodes) {
        match episode {
            Some(episode) => {
                let key = normalize_title_key(&episode.title);
                shows.entry(key).or_default().push((file, episode));
            }
            None => targets.push(target(folder, &[file], Kind::Film)),
        }
    }
    let fills_library = targets.is_empty() && shows.len() == 1;
    // 这时媒体库的目录名才可能是它的片名。
    let named_by_library = library_title(library).filter(|_| fills_library);
    for show in shows.into_values() {
        let (files, episodes): (Vec<_>, Vec<_>) = show.into_iter().unzip();
        let own = episodes[0].title.as_str();
        let title = if own.is_empty() {
            named_by_library.unwrap_or("")
        } else {
            own
        };
        let kind = Kind::Show {
            title: title.to_owned(),
            fills_library,
            episodes: files
                .iter()
                .map(|file| file.id)
                .zip(episodes.iter().cloned())
                .collect(),
        };
        targets.push(target(folder, &files, kind));
    }
    targets
}

/// 直接在一个目录里的正片要怎样刮削。
pub fn folder_targets(
    store: &ReadOnlyStore,
    library: &str,
    folder: &str,
    scraper: &str,
) -> Result<Vec<Target>, QueryError> {
    let files = episode_files(store.connection(), library, folder, FolderReach::Exact)?;
    let files = files.into_iter().map(|file| File {
        id: file.id,
        name: path_name(&file.path).to_owned(),
        is_complete: false,
    });
    let files: Vec<_> = files.collect();
    Ok(if files.is_empty() {
        Vec::new()
    } else {
        split(library, scraper, folder, files)
    })
}

/// 媒体库里要看的全部目标，按 [`Target::id`] 排序。
pub fn targets(
    store: &ReadOnlyStore,
    library: &str,
    scraper: &str,
) -> Result<Vec<Target>, QueryError> {
    let mut folders: HashMap<String, Vec<File>> = HashMap::new();
    let mut after = 0;
    loop {
        let page = scrape_targets(store.connection(), library, after, PAGE)?;
        let Some(last) = page.last().and_then(Row::id) else {
            break;
        };
        after = last;
        for row in &page {
            let file = File {
                id: row.id().unwrap_or_default(),
                name: path_name(row.text("path").unwrap_or("")).to_owned(),
                is_complete: is_complete(row),
            };
            let folder = folder_of(row);
            match folders.get_mut(folder) {
                Some(files) => files.push(file),
                None => {
                    folders.insert(folder.to_owned(), vec![file]);
                }
            }
        }
    }
    let folders = folders.into_iter();
    let targets = folders.flat_map(|(folder, files)| split(library, scraper, &folder, files));
    let mut targets: Vec<_> = targets.collect();
    targets.sort_by_key(Target::id);
    Ok(targets)
}
