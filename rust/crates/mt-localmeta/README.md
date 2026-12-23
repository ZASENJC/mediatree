# mt-localmeta

从磁盘上读取媒体旁边的信息：封面、NFO、单集剧照、外挂音轨、文件夹名里的年份、特典目录。
行为以 `services/folders.py`、`covers.py`、`subtitles.py` 为准，规格见 [scan.md](../../../docs/rust-refactor/specs/scan.md)。

## 目录只读一次

所有查找都通过 `DirCache`，每个目录在一次扫描或一次请求里只 `readdir` 一次。用完即丢，不要长期持有，
否则看不到新文件。外挂音轨按文件夹收集一次，再逐个视频取：

```rust
let mut dirs = DirCache::new(&DiskFs);
let audio = FolderAudio::collect(&mut dirs, folder);
for name in videos {
    let tracks = audio.tracks_for(name);
    let still = find_local_episode_still(&mut dirs, &join(folder, name));
}
```

单个视频用 `find_external_audio_tracks`。字幕匹配复用同一套规则：`search_dirs` 给出要找的目录，
`count_videos` 判断文件夹是否只有一个视频（扩展名比扫描入库的 `mt_naming::VIDEO_EXTS` 多），
`RelatedName` 与 `match_score` 给文件名打分。测试或其他存储可以自己实现 `MediaFs`。

## 约束

- 封面、NFO 和剧照的候选顺序是固定的；Python 用集合遍历，每次重启结果可能不同。
- 文件夹里有多个视频时，只认 `movie.nfo` 和 `tvshow.nfo`。其他 NFO 属于某一个视频，不能套给整个文件夹。
- NFO 上限 4 MiB，禁用 DTD，因此没有实体展开和外部实体。解析失败返回 `None`，不影响扫描。
- NFO 里的编号只认写明了来源的（DIFF-130）。没有写来源的 `<id>` 只有 IMDb 编号能认出来，数字不猜。编号说的是哪种条目
  要看 `nfo_type`：`episodedetails` 里的是单集的编号，不是剧的。
- 文件名不是 UTF-8 的条目会跳过并记录警告，数据库里无法保存这种路径。
- `CoverFinder` 把约定的封面名和与视频同名的图（`named`）同其他图（`other`）分开，前者比来源封面优先（DIFF-134）。
  剧集的同名图多半是剧照，所以先用上级目录里约定的封面；电影先用自己的同名图。别的视频的图和集号不同的图不算。
- `find_own_cover` 只找与视频同名的图，给平铺存放的影片用（DIFF-122）；文件名要完全一致，分大小写。
- 失效的符号链接不算封面、剧照或音轨。
- 路径用绝对路径，`/` 分隔，末尾不带 `/`。
