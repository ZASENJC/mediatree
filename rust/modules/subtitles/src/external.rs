use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mt_localmeta::{
    count_videos, guess_language, join, match_score, search_dirs, split_path, DirCache, DiskFs,
    RelatedName, SUBTITLE_DIR_NAMES,
};
use mt_naming::py::{lower_suffix, path_stem};

const SUBTITLE_EXTS: [&str; 6] = [".srt", ".ass", ".ssa", ".vtt", ".sub", ".idx"];
/// 浏览器能显示的格式。
const TEXT_EXTS: [&str; 4] = [".srt", ".ass", ".ssa", ".vtt"];

/// 没有名字相符的字幕时，同一影片目录里的字幕与唯一的一个候选也可以用。
const SAME_FOLDER: u32 = 35;
const ONLY_CANDIDATE: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalSubtitle {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) language: &'static str,
    /// 小写扩展名，不带点。
    pub(crate) format: String,
}

impl ExternalSubtitle {
    pub(crate) fn web_supported(&self) -> bool {
        TEXT_EXTS.iter().any(|ext| ext[1..] == self.format)
    }
}

/// 影片的外挂字幕，最相符的在前。顺序决定轨道号，与 Python 相同。
pub(crate) fn find(media_root: &Path, video: &str) -> Vec<ExternalSubtitle> {
    let Ok(root) = mt_fs::Root::new(media_root) else {
        return Vec::new();
    };
    // 媒体目录本身可以是链接，数据库里的路径两种写法都有。
    let inside = |path: &str| {
        std::path::absolute(path)
            .is_ok_and(|path| path.starts_with(media_root) || path.starts_with(root.as_path()))
    };
    let (folder, video_name) = split_path(video);
    let mut dirs = DirCache::new(&DiskFs);
    if !inside(folder) || dirs.list(folder).is_none() {
        return Vec::new();
    }
    let mut candidates = collect(&mut dirs, folder);
    // 影片直接放在媒体根目录时，上级目录已经在根外。
    candidates.retain(|(dir, _)| inside(dir));
    let place = Place {
        folder,
        video: RelatedName::new(path_stem(video_name)),
        single_video: count_videos(&mut dirs, folder) <= 1,
    };
    let mut scored: Vec<_> = candidates
        .iter()
        .map(|(dir, name)| (place.score(dir, name), dir, name))
        .filter(|(score, ..)| *score > 0)
        .collect();
    if let ([], [(dir, name)]) = (&scored[..], &candidates[..]) {
        scored.push((ONLY_CANDIDATE, dir, name));
    }
    scored.sort_by_cached_key(|(score, _, name)| (Reverse(*score), name.to_lowercase()));
    let subtitles = scored.into_iter().map(|(_, dir, name)| ExternalSubtitle {
        path: join(dir, name),
        name: name.clone(),
        language: guess_language(path_stem(name)),
        format: lower_suffix(name).trim_start_matches('.').to_owned(),
    });
    subtitles.collect()
}

/// 所有查找目录及其下一级目录里的字幕文件（目录、文件名），同一文件只留一份。
fn collect(dirs: &mut DirCache<'_>, folder: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for dir in search_dirs(dirs, folder) {
        let Some(listing) = dirs.list(&dir) else {
            continue;
        };
        let nested = listing.entries().iter().map(|entry| &entry.name);
        let nested: Vec<_> = nested
            .filter(|name| listing.has_dir(name))
            .map(|name| join(&dir, name))
            .collect();
        for dir in std::iter::once(dir).chain(nested) {
            let Some(listing) = dirs.list(&dir) else {
                continue;
            };
            let names = listing
                .files()
                .filter(|name| SUBTITLE_EXTS.contains(&lower_suffix(name).as_str()));
            found.extend(names.map(|name| (dir.clone(), name.to_owned())));
        }
    }
    if found.len() > 1 {
        let mut seen = HashSet::new();
        found.retain(|(dir, name)| {
            let stat = dirs.fs().stat(&join(dir, name));
            stat.map_or(true, |stat| seen.insert(stat.id))
        });
    }
    found.sort_by_cached_key(|(dir, name)| (split_path(dir).1.to_lowercase(), name.to_lowercase()));
    found
}

/// 影片及其所在目录。
struct Place<'a> {
    folder: &'a str,
    video: RelatedName,
    single_video: bool,
}

impl Place<'_> {
    fn score(&self, dir: &str, name: &str) -> u32 {
        let related = RelatedName::new(path_stem(name));
        let score = match_score(&self.video, &related);
        let same_episode = match (self.video.episode(), related.episode()) {
            (Some(wanted), Some(episode)) => wanted == episode,
            _ => true,
        };
        if score == 0 && same_episode && self.belongs(dir, name) {
            return SAME_FOLDER;
        }
        score
    }

    /// 名字对不上，但所在位置说明它属于这部影片。
    fn belongs(&self, dir: &str, name: &str) -> bool {
        if !TEXT_EXTS.contains(&lower_suffix(name).as_str()) {
            return false;
        }
        let (above, dir_name) = split_path(dir);
        if self.single_video {
            let beside = |dir: &str| {
                let (above, name) = split_path(dir);
                SUBTITLE_DIR_NAMES.contains(&name)
                    && (above == self.folder || above == split_path(self.folder).0)
            };
            if dir == self.folder || beside(dir) || beside(above) {
                return true;
            }
        }
        let dir_name = RelatedName::new(dir_name);
        let folder_name = RelatedName::new(split_path(self.folder).1);
        !dir_name.normalized().is_empty()
            && [self.video.normalized(), folder_name.normalized()].contains(&dir_name.normalized())
    }
}

/// 播放器先取轨道列表，紧接着逐条取字幕，不必每次都重新列目录。
const KEEP: Duration = Duration::from_secs(5);
const MAX_ENTRIES: usize = 256;

type Found = Arc<Vec<ExternalSubtitle>>;

#[derive(Default)]
pub(crate) struct ExternalCache {
    entries: Mutex<HashMap<String, (Instant, Found)>>,
}

impl ExternalCache {
    pub(crate) fn find(&self, media_root: &Path, video: &str) -> Found {
        let fresh = |created: &Instant| created.elapsed() < KEEP;
        if let Some((created, found)) = sdk::lock(&self.entries).get(video) {
            if fresh(created) {
                return Arc::clone(found);
            }
        }
        let found = Arc::new(find(media_root, video));
        let mut entries = sdk::lock(&self.entries);
        if entries.len() >= MAX_ENTRIES {
            entries.retain(|_, (created, _)| fresh(created));
        }
        if entries.len() < MAX_ENTRIES {
            entries.insert(video.to_owned(), (Instant::now(), Arc::clone(&found)));
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    /// 金标的 `synthetic` 部分：每例建出同样的目录再查找。
    #[test]
    fn matches_the_synthetic_golden() {
        let golden = "../../../fixtures/golden/playback_subtitles/external_matching.json";
        let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join(golden);
        let golden: serde_json::Value = serde_json::from_slice(&fs::read(golden).unwrap()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let cases = golden["synthetic"].as_array().unwrap();
        assert_eq!(cases.len(), 15);
        let text = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
        let touch = |path: &Path| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, path.to_str().unwrap()).unwrap();
        };
        for case in cases {
            let name = text(&case["case"]);
            let place = |path: String| root.join(path.strip_prefix("<tmp>/").unwrap());
            let folder = root.join("matching").join(&name);
            let video = folder.join(text(&case["video"]));
            touch(&video);
            for extra in case["extra_videos"].as_array().unwrap() {
                touch(&video.with_file_name(text(extra)));
            }
            for subtitle in case["subtitle_files"].as_array().unwrap() {
                touch(&place(text(subtitle)));
            }
            let found: Vec<_> = find(&root, video.to_str().unwrap())
                .into_iter()
                .map(|subtitle| (PathBuf::from(subtitle.path), subtitle.language.to_owned()))
                .collect();
            let matched = case["matched"].as_array().unwrap().iter();
            let expected = matched.map(|m| (place(text(&m["path"])), text(&m["language"])));
            assert_eq!(found, expected.collect::<Vec<_>>(), "{name}");
        }
    }

    // DIFF-112
    #[test]
    fn nothing_outside_the_media_root_is_offered() {
        let parent = tempfile::tempdir().unwrap();
        let parent = parent.path().canonicalize().unwrap();
        let root = parent.join("media");
        for path in ["media/a.mkv", "Subs/a.srt"] {
            fs::create_dir_all(parent.join(path).parent().unwrap()).unwrap();
            fs::write(parent.join(path), "x").unwrap();
        }
        assert_eq!(find(&root, root.join("a.mkv").to_str().unwrap()), []);
        let outside = parent.join("Subs/a.mkv");
        assert_eq!(find(&root, outside.to_str().unwrap()), []);
        assert_eq!(find(&root, root.join("gone/a.mkv").to_str().unwrap()), []);
    }

    #[test]
    fn hard_links_are_listed_once() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        fs::create_dir(root.join("Subs")).unwrap();
        fs::write(root.join("a.mkv"), "x").unwrap();
        fs::write(root.join("a.srt"), "x").unwrap();
        fs::hard_link(root.join("a.srt"), root.join("Subs/a.srt")).unwrap();
        let found = find(&root, root.join("a.mkv").to_str().unwrap());
        assert_eq!(found.len(), 1);
    }
}
