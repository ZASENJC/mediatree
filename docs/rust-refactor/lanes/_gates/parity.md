# 新旧两版对比与数据往返

- 日期：2026-12-23。Python 基线 `backend/`（冻结，1.1.02）；Rust 基线 `int/next` `9fdfde2`，往返用 `f3bc420`。
- 结论：**不通过**。数据往返没有丢数据，但还有未登记的差异和未修好的缺陷，见下。
- 范围：P2 和 P6 里“逐接口对比”和“Python → Rust → Python 往返”两项。

## 结果

| 检查 | 命令 | 结果 |
|---|---|---|
| 录制的语料 | `corpus.py --only recorded` | 250 条，220 条相同，其余都有对应的 DIFF；DIFF-130 待修 20 处 |
| 全新安装 | `corpus.py --only first_run` | 35 条，31 条相同，2 条未登记 |
| 补充的边界情况 | `corpus.py --only extra` | 898 条，762 条相同，87 条未登记 |
| 旧→新→旧、新→旧→新 | `roundtrip.py` | 155 项通过，2 处不一致，同一个原因 |
| 对比方法自检 | `corpus.py --self --only recorded` | 250 条全部相同，数据库 0 差异；补充的两组没有做自检 |

103 条路由都发过请求。往返核对了播放进度、收藏、标签、分类、媒体库密码、管理员账号、登录令牌、设置、
改名后的记录、封面缓存、备份恢复、表结构和 `integrity_check`。

## 待修

| 问题 | 车道 |
|---|---|
| 新版的备份在旧版里恢复返回 500（数据已恢复）：`storaged/src/admin/mod.rs` 的 `seal()` 去掉了 WAL 标记 | storaged |
| DIFF-130：有 NFO 和海报的影片不再联网补全 | metadata |
| JSON 接口不检查 `Content-Type`，旧版返回 422：`sdk/src/web/body.rs` | sdk |
| 刮削来源为 `none` 的媒体库扫描后状态是 `done`，应为 `disabled`：`scan/src/status.rs` | scan |
| 分类里的影片编号是文字时，按分类筛选返回全部影片：`mt-store/src/queries/movies.rs` 的 `category_movie_ids()` | catalog |
| 给不存在的影片加标签返回 500；影片时长能存进文字，换回旧版后详情页返回 500 | catalog |
| `/api/config` 的数字写错返回 500 | host |

## 未登记差异

- 超出 64 位的编号和分页参数、`NaN`、数字密码、把目录当文件请求：旧版 500（`NaN` 不一定），新版给出明确回答。
- `/api/config` 的 422 说明是一句中文，旧版是数组。
- 编号为空、方法不对、两个编号都不合法时的 404/405/422 细节。
- 静态文件不支持 Range；`/fonts/` 缓存一天。

## 没有比较

- `updater.perform` 的成功路径（需要真实发布）、`updater.rollback`（DIFF-128）、旧 Python 插件（DIFF-014）。
- 换镜像的过程、性能、真实网络刮削：不在本报告范围，本车道没有测。
- 日志接口只比状态码。

## 升级时要提醒用户

旧版的“完整备份”会漏掉还在 WAL 里的数据（DIFF-002）。实测旧版恢复自己的完整备份后，影片和进度全空。
切换前请用“核心备份”，或停掉容器再复制数据目录。
