# user-state

播放进度、已看标记和最近观看，共 3 条路由。二进制是 `mod-user-state`，由 host 拉起。

- **进度先落库再回答。** 写入是 storaged 的 `user_state.save_progress_with_watched`，在一个事务里同时更新
  进度和 `watched` 标签；本模块不缓存任何状态，重启不会丢失已确认的进度，恢复备份后也不需要清理。
- **响应就是命令的结果**，字段和键的顺序由 storaged 与 Python 对齐；影片不存在时是 200 加 `ok: false`。
- **续播截图由封面模块生成。** 请求带 `snapshot` 且看过 60 秒、没有看完时发布 `playback.progress_saved`；
  剧集和特殊集不发。发布失败不影响保存结果。
- 收藏和手动标记已看属于 `catalog` 的标签接口。
