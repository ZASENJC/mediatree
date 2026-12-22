# subtitles

字幕轨道列表、字幕内容（ASS 原样，其余转成 WebVTT）、外挂字幕原文件下载，以及渲染字幕用的字体。

## 能力

- 提供 `subtitles.external@1`：`GET /internal/subtitles/movies/{movie_id}/external` →
  `[{"index":1000,"name":"影片.chs.srt"}, …]`，影片不存在时 404。`index` 就是 `/api/subtitle*/…` 的轨道号。
- 可选依赖 `media.probe@1`，取内嵌字幕。不可用时只剩外挂字幕。

轨道号：内嵌字幕是它在 ffprobe 流列表中的位置，外挂字幕从 1000 开始，按匹配程度排列。

## 约束

- 外挂字幕的匹配规则与音轨共用 `mt-localmeta`；本模块只加了 OpenList 式的同目录规则和“唯一候选”规则。
  影片与候选都必须在媒体根目录内。结果缓存 5 秒，播放器取列表与取内容时轨道号一致。
- 编码（DIFF-046）：BOM → UTF-8（容忍个别坏字节）→ `chardetng` 按字符频次判断。文件名里的语言标记只在判断结果
  与它矛盾时采用，因为 `.cht` 字幕也常用 GBK 保存。没有 BOM 的 UTF-16 不识别。
- `.srt`、`.vtt`、`.ass`、`.ssa` 自己解码；`.sub`、`.idx` 与内嵌字幕交给 ffmpeg，最多两个同时运行，每次 30 秒。
  ffmpeg 没有名为 `ssa` 的封装格式，内嵌 SSA 也用 `-f ass` 取出。
- 单个字幕上限 32 MiB。只缓存 ffmpeg 的结果，共 32 MiB、256 条，文件的修改时间或大小变了就不再命中。
- 字幕内容的 `HEAD` 没有缓存时也会运行一次 ffmpeg，否则无法知道状态和长度；结果留给随后的 `GET`。
- 字体存在 `$DATA_DIR/fonts`，保留原文件名，同名覆盖（DIFF-016）；边收边写，上限 128 MiB，
  中断或内容不是字体时不留文件。只核对开头的格式标记，不保证字体完整。
- 族名读不出时用文件名，WOFF2 总是如此，与 Python 相同。`tests/fixtures` 的样本由 fontTools 生成。
- 系统字体在第一次用到时查找，运行期间不再更新。
