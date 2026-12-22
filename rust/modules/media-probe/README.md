# media-probe

用 ffprobe 读取媒体信息。对外是 `GET /api/media-info/{movie_id}`，对其他模块提供 `media.probe@1`。

## `media.probe@1`

`GET /internal/media-probe/movies/{movie_id}`

```json
{ "duration": 2.005,
  "streams": [{ "index": 0, "codec_type": "video", "codec_name": "h264", "channels": 0, "language": null, "title": null }] }
```

- `streams` 保持 ffprobe 的顺序。内嵌字幕的轨道号是数组下标，传给 `ffmpeg -map` 的是 `index`。
- 影片不存在、文件缺失或不在媒体目录内时返回 404；文件无法识别时返回 200、`duration` 为 0、`streams` 为空。
- 按影片编号查询，不接受路径，调用方不能借它读媒体目录以外的文件。

## 约束

- 全模块最多同时运行 4 个 ffprobe，同一文件的并发请求只探测一次。
- 缓存键含路径、修改时间和大小。成功的结果保留 10 分钟，失败的保留 30 秒，最多 256 条。
- `HEAD /api/media-info` 没有缓存时也会运行一次 ffprobe（最长 15 秒），结果留给随后的 `GET`。
- 文件缺失时 `/api/media-info` 只有 `duration`（整数 0）、`video_codec`、`audio_codec`、`external_audio_tracks`，
  没有 `audio_channels` 和 `container`，与 Python 相同。
- ffprobe 的期限是 15 秒：媒体信息与字幕轨道共用一次探测，Python 分别是 10 秒和 15 秒。
- 测试把 `fixtures/media` 复制到 cargo 的临时目录，需要 `PATH` 里有真实的 ffprobe。
  `tests/support` 由 playback 和 subtitles 共用，三个模块各自对照 `route_matrix.json` 与 `route_contract.json`
  里自己的路由。
- 金标 `sync_subprocess.json` 没有测试读取：它列出 Python 在事件循环里同步启动进程的位置，
  改为异步限流后的行为由三个模块注明 DIFF-010 的测试覆盖。
