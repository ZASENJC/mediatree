# 08 · 验证体系与验收场景

## 1. 测试分层

| 层 | 工具 | 对象 | 何时运行 |
|---|---|---|---|
| 纯函数金标 | `cargo test` + `fixtures/golden/*.json` | `mt-naming`、`mt-localmeta`、`mt-auth`、`py_json_dumps`、updater 的脚本生成函数 | 每个 PR |
| 单元测试 | `cargo test` / Vitest | 各 crate / 各功能包 | 每个 PR |
| 模块集成 | sdk 进程内运行方式 + 临时数据库 + 回放上游 | 单个模块的全部路由 | 每个 PR |
| 契约对比 | `contract-harness` | Python 与 Rust 的 HTTP 响应和数据库导出 | 每个 PR 跑冒烟子集；每晚跑全量 |
| 隔离与热替换 | `tools/demo-*` 脚本 | host、gateway 加上全部模块 | 涉及模块的 PR；每个波次门槛 |
| E2E | Playwright（Web）+ Android 模拟器 | 前端用户流程 | 每晚；门槛 |
| 性能 | `hyperfine`、`oha` / `wrk`、`/proc` 采样 | 见第 5 节 | 门槛 |
| 安全 | 专项用例 + `cargo deny` + `security-reviewer` | 鉴权、路径、网络、解压、更新 | 每个 PR 跑相关用例；门槛跑全量 |

覆盖率要求：纯函数库 ≥ 90%，模块 ≥ 80%（`cargo llvm-cov`）；前端 SDK 和应用壳 ≥ 80%（Vitest）。

## 2. contract-harness（A10）

```
contract-harness run \
  --left  http://127.0.0.1:27581   # Python（冻结基线，使用数据库副本 A）
  --right http://127.0.0.1:27582   # Rust（使用数据库副本 B，与 A 完全相同）
  --corpus fixtures/http-corpus/ \
  --rules contracts/diff-rules.yaml \
  --db-left data-a/browser.db --db-right data-b/browser.db \
  --report out/harness/
```

- **请求回放**：按语料顺序依次发出（写请求会改变状态，所以两边必须从同一个数据库副本开始，按相同顺序执行）。
- **归一化**：时间戳字段（按规则列出的字段路径）、ULID / nonce / token 只比较格式；`ORDER BY RANDOM()` 的接口只比较元素集合；响应头只比较白名单内的（`Content-Type`、`Content-Range`、`Content-Length`、`Accept-Ranges`、`Cache-Control`、`Content-Disposition`、`X-Content-Duration`、`X-Transcode-*`、`Access-Control-*`）。
- **比较**：状态码完全相同；JSON 结构递归比较（区分 `int` 和 `float`，区分 `null` 和缺省字段）；字节流比较 sha256 和长度。
- **数据库导出比较**：每张表按自然键对齐（`movies` 用 `path`，`user_data` 用 `(user_id, item_id)` 并把 item_id 映射成 path，`tags` 用 `(path, tag)`，`scraper_cache` 用 `(source, query)`，`javdb_cache` 用 `code`，其余表用主键），逐列比较。
- **差异放行**：只有 `diff-rules.yaml` 中登记了、并引用已批准 DIFF 编号的差异才放行；其余差异一律判为失败，**不接受百分比容错**。
- **报告**：JSON（供 CI 使用）和 HTML（供人查看），列出每条差异的请求、左右两侧的响应，以及命中的规则。

## 3. 金标生成（B 车道）

- 脚本放在 `tools/golden/<topic>.py`，用冻结的 Python 运行：`PYTHONPATH=backend python3.11 -I tools/golden/<topic>.py --out fixtures/golden/<topic>/`。
- 运行时不访问网络（上游一律使用 `fixtures/upstream/` 回放），不依赖本机时区（设置 `TZ=UTC`），也不依赖文件 mtime（夹具生成时固定 mtime）。
- 输出文件按 key 排序，使用 UTF-8，并附带 `MANIFEST.json`（输入的 sha256、基线 commit、生成命令）。
- Rust 测试读取同一份输入，产出结果后逐条比较；失败时打印“输入 / 期望 / 实际”，方便定位。

## 4. 验收场景（重构本身的最终验收）

### 4.1 模块独立性
- 依次对每个模块（catalog、user-state、scan、watcher、metadata、每个 plugin-runner、artwork、media-probe、playback、subtitles、backup、updater、storaged、gateway）执行 `kill -9`：
  - 被 kill 模块的路由在 1 秒内返回 503（不是 502 或连接错误）；
  - 其他功能按 [02-architecture.md](02-architecture.md#4-降级规则) 中的降级表表现；
  - 模块按退避策略恢复；连续失败后进入 `disabled`，并在界面上显示出来。
- 通过 `/api/modules/{id}/disable` 停用刮削、扫描、字幕、更新模块后，首页、详情和播放仍可正常使用。

### 4.2 热替换
- 在 100 rps 的列表请求负载下替换 catalog：失败请求数为 0，p99 延迟增幅不超过 50%。
- 一个持续 10 分钟的 Range 读取，在 playback 替换期间不中断；替换后的 seek 请求由新代次处理。
- 刮削进行中替换 metadata：任务从检查点继续；数据库导出与不替换时的结果完全相同（没有重复写入，也没有遗漏）。
- 新版本健康检查失败：自动回退，旧版本持续提供服务；更新状态中显示中文原因。
- 前端：home 功能包热替换后，状态快照能恢复；播放页打开期间不会替换播放器功能包。

### 4.3 数据安全
- 卸载媒体挂载点后扫描：没有任何行被删除，`cleanup_skipped` 中有原因。
- 金标用户库副本由 Rust 直接打开：ID、观看进度、收藏、已看状态与 Python 完全一致。
- WAL 中存在未 checkpoint 的写入时做完整备份：恢复后这些写入还在（DIFF-002）。
- 扫描进行中执行恢复：扫描被暂停或中止，恢复完成后 `integrity_check` 结果为 ok（DIFF-007）。
- “Python → Rust → Python”往返后，`movies`、`user_data`、`tags` 的哈希一致（G6）。

### 4.4 播放正确性
- Range 矩阵：`bytes=0-`、`bytes=0-0`、`bytes=100-199`、`bytes=-500`、`bytes=-0`、`bytes=999999999-`（返回 416）、`bytes=200-100`（返回 416）、`bytes=0-999999999`（裁剪到文件末尾）、`bytes=0-1,5-6`（按 DIFF-001 处理）、格式错误的值，以及不带 Range 的完整请求。比较状态码、`Content-Range`、`Content-Length` 和字节内容。
- 转码：`?transcode=audio` / `full` 加上 `start=`；比较响应头；客户端在 1 秒、10 秒、60 秒时断开，ffmpeg 进程都在 2 秒内消失（统计 `/proc` 中的残留进程数为 0）。
- 10 路并发转码加上随机 seek，持续 10 分钟：没有残留进程，RSS 稳定。
- 字幕：内嵌 ASS 原样透传，SRT 转为 VTT，外挂 GBK / Big5 / UTF-16 字幕都能正确识别编码；字体列表和下载正常。
- AC3 / EAC3 文件在浏览器中自动走转码；播放页标题显示 `▶` / `⏸` 加片名。

### 4.5 安全
- 管理员未配置时，用默认密钥伪造的媒体 token 被拒绝（DIFF-004）。
- 客户端伪造 `X-MT-Auth: app`、`X-MT-Internal-Token` 都无效。
- 直接连接模块的 UDS 而不带内部令牌：被拒绝。
- 路径穿越（`/api/media/../../etc/passwd`，以及 URL 编码后的变体）、符号链接逃逸、指向内网的 SSRF 重定向、超大图片、zip 炸弹 / tar 炸弹、恶意插件清单：全部被拦截。
- 签名错误或被篡改的模块包、功能包、应用包：一律拒绝激活。
- 更新日志和 `status.json` 中不出现密码或 token 的原文。
- config.json 损坏时，`/api/auth/setup` **不会**重新开放（DIFF-006）。

### 4.6 业务兼容
- `sp` 特殊集隔离：不出现在首页、搜索、收藏、最近观看、剧集列表中；能通过文件夹的特殊集接口看到。
- 文件夹页面优先使用中文 Logo，其次英文 Logo，最后用文字标题；剧集卡片优先用剧照，其次用共享横图；共享图片的 URL 可被缓存，卡片保持 16:9。
- 把刮削器设为 `none`：正在进行的刮削立即停止，已刮削的字段被清空。
- 手动扫描、rescrape、手动应用都绕过刮削缓存；自动扫描使用缓存。

### 4.7 前端生命周期
- 功能包加载失败（服务器返回 404 或签名错误）：只在该区域显示错误和“重试”按钮，导航和其他功能包不受影响。
- 卸载检查（[04-hot-swap.md](04-hot-swap.md#63-卸载检查f7-自动化测试)）对每个功能包都通过。
- 连接 Python 后端（没有清单接口）时，自动使用内置功能包，所有页面正常。
- Android：分别连接 Rust 和 Python 两种服务器，验证字幕、全屏、切换服务器地址、在后台和前台之间切换。

## 5. 性能基线与对比方法

| 指标 | 方法 | 说明 |
|---|---|---|
| 冷启动到 `/api/health` 返回 200 | 从 `docker run` 开始计时 | 各测 10 次 |
| 常驻内存 | 空闲 5 分钟后，统计所有进程的 RSS 之和 | 多进程架构可能更高，如实报告 |
| 扫描耗时 | A4 生成的 1 万文件夹具，冷缓存和热缓存各测一次 | 只测扫描，不含刮削 |
| 扫描期间的读延迟 | 扫描进行中，对 `/api/movies` 施加 50 rps，测 p50 和 p95 | 这是本次重构最主要的预期收益 |
| 刮削吞吐 | 回放上游、不做限速，统计每分钟完成的文件夹数 | — |
| 转码并发 | 10 路，统计 CPU、线程数、RSS | Rust 不应为每路转码占用一个线程 |
| 首屏 | Lighthouse（桌面端）测 FCP、LCP；主包体积（gzip 后） | 对比改造前后 |

要求：同一台机器、同一份夹具，每项至少测 5 次，报告中位数和 p95；不允许拿不同机器上的数据做对比；**不预先承诺**提速倍数。

### 5.1 指标 4 的 DVFS 陷阱（A8 实测，**必须遵守**）

在 macOS 上直接按上表字面测「扫描期 vs 空闲」，会得到**扫描期间接口更快**的结论（实测 p50 5.1 ms vs 8.6 ms）。这不是后端行为，是**动态调频（DVFS）**：

| 对照组 | p50 | 说明 |
|---|---|---|
| 纯空闲 | 8.63 ms | CPU 降频，单请求跑在低频上 |
| 空闲 + **1 个** `yes` 烧机 | 4.55 ms | 频率被拉满，**什么都没改，就快了 90%** |
| 烧 2 / 4 / 6 个 | 4.70 / 4.80 / 4.90 ms | 再多不提升，反而因核竞争略升 |
| 扫描期间 | 5.12 ms | 扫描占满一个核 → 频率被拉满 |
| 扫描后空闲 | 8.6 ms 左右 | 可逆，确认是频率而非状态污染 |

`caffeinate` 组排除了 App Nap 这一替代解释（8.41 vs 8.47 ms，无差异）。

**结论：扫描自己的开销抵消了它带来的频率收益。** 真实干扰必须用**频率配对**：

```
净干扰 = D(扫描期) − C(空闲 + 1 个烧机) = +0.57 ms / +13%
（同时扫描本身比不配对时慢 15%）
```

**约定**：
1. 指标 4 一律用 `tools/golden/perf_scan_interference.py` 的配对方法，**禁止**直接拿「扫描期 vs 空闲」相减。否则 Rust 阶段会把这 +13% 误读成 −41% 的「改善」。
2. 每轮采样记录当时的 `load average`，并在报告里给出。
3. 转码指标必须**分进程归因**：10 路转码的 783 线程里有 770 个是 ffmpeg 的，主进程只有 13 线程 / 75 MB。不分归因会把 ffmpeg 的成本算到实现头上。
4. 基线数字见 [lanes/_gates/baseline.md](lanes/_gates/baseline.md)（A8 产出，含环境、方法、未完成项与复现命令）。

## 5.2 Rust 工具链要求（**验证者必读**）

`rust/` 的完整测试**必须用 rustup 的 cargo**：

```bash
PATH="$HOME/.cargo/bin:$PATH" cargo test --workspace
```

本机 `PATH` 上的 Homebrew cargo 没有 wasm sysroot，会以 `E0463: can't find crate for 'core'` 失败在 `plugin-runner` 与两个 Wasm 插件 crate 上——**这是工具链问题，不是实现缺陷**。用错 cargo 会让验证者把一批无关失败记到实现账上。

`cargo deny check` 不带参数时还会跑 `advisories`，需要联网拉 RustSec 数据库；离线时用 `cargo deny check bans licenses sources`。

### 5.3 压测必须用 Bearer，不能用 Basic（C9 实测，**必读**）

`mt-auth` 的 Basic 校验**每请求跑 100,000 次 PBKDF2**。C9 实测：

| 认证方式 | 单请求耗时 |
|---|---|
| Basic | **1.23 s** |
| Bearer | **0.8 ms** |

C9 第一版压测用 Basic，p99 报出 **5000 ms** —— **量的是密钥派生，不是平台性能**。Rust 平台本身的 p99 是 8.0 ms。

**约定**：
1. **所有延迟与吞吐断言一律用 Bearer**（真实浏览器登录后用的也是 Bearer，所以这更接近真实负载）。
2. Basic 只在"兼容外部播放器"这类功能测试里用，**不参与性能对比**。
3. 若必须测 Basic 路径，单独列为"认证开销"指标，不与平台指标混算。

不遵守这条会得出"Rust 比 Python 慢三个数量级"的错误结论。

## 6. 门槛报告格式（`lanes/_gates/<wave>.md`）

```
# <波次> 门槛报告
- 日期 / 基线 commit / rust-refactor commit
- 结论：通过 / 有条件通过（列出条件）/ 不通过
- 通过项（附命令与输出摘要）
- 失败项（复现步骤、日志路径、负责车道）
- 未登记差异（必须为 0，否则不通过）
- 性能对比表
- 风险与下一波次的调整
```
