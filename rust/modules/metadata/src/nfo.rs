//! 影片旁边的 NFO：来源编号用来匹配，写明的标题、日期和时长比来源的优先（DIFF-130）。

use mt_localmeta::{find_nfo_file, find_video_nfo, parse_nfo, split_path, DirCache, DiskFs, Nfo};
use mt_naming::py::path_name;
use mt_naming::{dir_videos, is_season_folder};
use mt_store::Row;
use serde_json::{json, Map, Value};

use crate::resolve::Clues;

/// 影片自己的 NFO，和其中的来源编号。
#[derive(Debug, Clone, Default)]
pub struct Local {
    pub nfo: Option<Nfo>,
    pub id: Option<ListedId>,
    /// 影片所在的目录里一部影片也没有。
    is_empty: bool,
}

/// NFO 写明的来源编号。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ListedId {
    /// `movie` 或 `tv`。
    kind: &'static str,
    /// 插件认得的写法，与文件夹名里的一样。
    marker: String,
}

/// NFO 说的是整部作品。`episodedetails` 说的是一集，标题和编号都不是剧的。
fn kind(nfo: &Nfo) -> Option<&'static str> {
    match nfo.nfo_type.as_str() {
        "movie" => Some("movie"),
        "tvshow" => Some("tv"),
        _ => None,
    }
}

impl ListedId {
    fn of(nfo: &Nfo) -> Option<Self> {
        let kind = kind(nfo)?;
        let tmdb = nfo.tmdb_id.map(|id| format!("[tmdbid={kind}:{id}]"));
        let marker = tmdb.or_else(|| Some(format!("[imdbid={}]", nfo.imdb_id.as_ref()?)))?;
        Some(Self { kind, marker })
    }

    /// 交给 `scraper` 的写法。只查另一种类型的刮削器会按同一个数字找到别的条目。
    #[must_use]
    pub fn for_scraper(&self, scraper: &str) -> Option<&str> {
        let fits = match scraper {
            "auto" => true,
            "tmdb_movie" => self.kind == "movie",
            "tmdb_tv" => self.kind == "tv",
            _ => false,
        };
        fits.then_some(self.marker.as_str())
    }
}

impl Local {
    pub async fn read(row: &Row, clues: &Clues) -> Self {
        let path = row.text("path").unwrap_or("").to_owned();
        let clues = clues.clone();
        sdk::web::blocking(move || Self::beside(&path, &clues)).await
    }

    fn beside(path: &str, clues: &Clues) -> Self {
        let mut dirs = DirCache::new(&DiskFs);
        let (folder, _) = split_path(path);
        let videos = dirs.list(folder).map(|listing| dir_videos(listing.files()));
        let videos = videos.map_or(0, |videos| videos.count);
        let is_alone = videos == 1;
        let file = match clues {
            Clues::Folder => find_nfo_file(&mut dirs, folder, is_alone),
            // 其他影片的 NFO 不能用。
            Clues::File { .. } => find_video_nfo(&mut dirs, path)
                .or_else(|| find_nfo_file(&mut dirs, folder, true).filter(|_| is_alone)),
            Clues::Show { fills_library, .. } => {
                find_nfo_file(&mut dirs, folder, false).filter(|_| *fills_library)
            }
        };
        let nfo = file.and_then(|file| parse_nfo(&DiskFs, &file));
        let mut id = nfo.as_ref().and_then(ListedId::of);
        if id.is_none() && *clues == Clues::Folder && is_season_folder(path_name(folder)) {
            // 剧的 NFO 在季目录的上一级。
            let file = find_nfo_file(&mut dirs, split_path(folder).0, false);
            let show = file.and_then(|file| parse_nfo(&DiskFs, &file));
            id = show
                .as_ref()
                .and_then(ListedId::of)
                .filter(|id| id.kind == "tv");
        }
        Self {
            nfo,
            id,
            is_empty: videos == 0,
        }
    }

    /// 扫描读到过 NFO，现在目录却是空的，说明媒体盘掉线了。等它回来才知道编号。
    #[must_use]
    pub fn is_offline(&self, row: &Row) -> bool {
        self.is_empty && has_scanned_nfo(row)
    }

    /// 用 NFO 写明的内容换掉来源的。
    pub fn prefer(&self, fields: &mut Map<String, Value>) {
        let Some(nfo) = self.nfo.as_ref().filter(|nfo| kind(nfo).is_some()) else {
            return;
        };
        let duration = nfo.runtime.filter(|minutes| *minutes > 0);
        for (column, value) in [
            ("title", nfo.title.as_ref().map(|title| json!(title))),
            (
                "release_date",
                nfo.premiered.as_ref().map(|date| json!(date)),
            ),
            ("duration", duration.map(|minutes| json!(minutes))),
        ] {
            if let Some(value) = value {
                fields.insert(column.to_owned(), value);
            }
        }
    }
}

/// 扫描时读到过 NFO。
fn has_scanned_nfo(row: &Row) -> bool {
    let local = row.text("local_metadata").unwrap_or("");
    let local: Value = serde_json::from_str(local).unwrap_or_default();
    local["nfo"].is_object()
}
