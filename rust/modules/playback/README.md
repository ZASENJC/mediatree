# playback

直接播放（`/api/stream/{id}`）、转码流（`?transcode=`）、媒体目录里的文件（`/api/media/…`），
以及外部播放器用的播放列表（`/api/external-play/{id}.m3u`）。

## 依赖

都是可选的，不可用、超时或答复异常时记日志并降级：

| 能力 | 请求 | 降级 |
|---|---|---|
| `media.probe@1` | `GET /internal/media-probe/movies/{id}`，只用 `duration` | 转码响应没有 `X-Content-Duration` |
| `subtitles.external@1` | `GET /internal/subtitles/movies/{id}/external`，用 `index` 与 `name` | 播放列表没有字幕行 |

`playback@1` 目前没有调用方，因此没有内部接口。

## 约束

- 影片路径来自数据库，必须在 `MT_MEDIA_ROOT` 之下，但其中的符号链接可以指向其他磁盘；
  `/api/media/` 的路径来自请求，解析链接后仍须在根内。
- 两条返回文件的路由都用 `sdk::web::OpenFile`（DIFF-001、DIFF-104 的 Range 解析、流式读取、类型判断都在那里）。
- `HEAD` 与 `GET` 的状态和响应头相同；带 `transcode` 时也不启动 ffmpeg（DIFF-097）。
- 转码不限并发也不限时。响应体被丢弃时 `mt-proc` 停止 ffmpeg；模块被 `kill -9` 时 ffmpeg 因管道关闭而退出。
- 转码命令行、响应头与 Python 逐项相同，改动要先登记 DIFF。
- `X-Forwarded-*` 由网关写入，模块据此生成播放列表里的链接。
