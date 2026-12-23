# P0 性能基线报告（A8）

> 卡：**A8 · 性能基线**｜车道：A｜分支：`rr/A8-perf-baseline`｜worktree：`/Volumes/STU/Code/mediatree-wt/A8`
> 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`（ADR-011）
> 测量时 worktree HEAD：`e6389c5`（已 rebase 到 `rust-refactor`，含 A4 的 mtime 修复 `b31d2f3`）
> 被测对象：**冻结的 Python 后端**（`backend/app/**`，本卡未做任何修改）
> 记录时间：2026-10-20T21:00Z – 2026-10-21T00:30Z
> 状态：**有条件完成** —— 7 项指标全部拿到 ≥5 次采样，4 项有必须读的口径限制，见 §9

---

## 0. 一页摘要

7 项指标全部完成采样（冷启动 10 次，其余各 5 次）。**这是基线记录，不是结论**：本报告不承诺任何提速倍数。

| # | 指标 | 中位数 | p95 | 采样数 | 关键限制 |
|---|---|---|---|---|---|
| 1 | 冷启动 → `/api/health` 200 | **0.261 s** | 0.451 s | 10 | 进程启动，**不是** `docker run`（§9.1） |
| 2 | 常驻内存（扫 1 万行后空闲 5 min） | **80.02 MB** | 81.20 MB | 5 | 单进程；双峰，见 §3 |
| 3 | 扫描 1 万文件（冷缓存） | **21.92 s** | 22.10 s | 5 | 不含刮削 |
| 3 | 扫描 1 万文件（热缓存） | **22.29 s** | 22.44 s | 5 | 与冷扫描几乎相同，原因见 §4 |
| 4 | 扫描期间读延迟（**频率配对后**） | **p50 5.12 ms / p95 6.09 ms** | p95 6.16 ms | 5 | **净干扰 +0.57 ms（+13%）**，见 §5 |
| 4 | 对照：空闲 + 1 个 CPU 烧机（只拉频率） | p50 4.55 ms / p95 5.47 ms | p95 5.56 ms | 5 | 这是"基线"，不是"改善" |
| 4 | 对照：纯空闲（不扫描、不烧机） | p50 8.63 ms / p95 11.39 ms | p95 11.4 ms | 5 | 被 DVFS 降频，§5.1 |
| 5 | 刮削吞吐（回放上游、不限速） | **13,755 文件夹/分钟** | 14,535 | 5 | 600/600 成功；回放表只有 48 条录制 |
| 6 | 10 路转码 | RSS **2,081 MB** / 线程 **783** / ffmpeg **10** | 2,119 MB / 783 | 5 | **770 个线程是 ffmpeg 的**，见 §7 |
| 7 | 首屏 FCP / LCP | **FCP 1,083 ms / LCP 1,130 ms** | 1,088 / 1,135 ms | 5 | 桌面端 Lighthouse |
| 7 | 首屏主包 gzip | **268,841 B** | — | 1 | JS 249,408 + CSS 19,433 |

**本卡最重要的发现（会影响后续所有性能对比）**

指标 4 第一次测出来是"扫描期间读延迟（p50 5.2 ms）**比空闲（8.6 ms）还低**"。
做了两组对照实验后确认：这不是后端行为，而是 **macOS 的 DVFS（动态调频）**——
空闲时 CPU 降频，只要有一个线程在烧 CPU，频率就被拉满，单请求服务端处理随之变快。
1 个 `yes` 进程就能让 p50 从 8.59 ms 掉到 4.53 ms，且再多烧机也不再变（§5.1）。

所以本报告**不用"扫描期 vs 空闲"这个差**去描述干扰，而是用**频率配对**的两组：
`C = 空闲 + 1 个烧机（只拉频率、不做 I/O）` vs `D = 真正扫描期间`。
`D − C = +0.57 ms（p50）/ +0.62 ms（p95），即 +13%`。
**后续 Rust 对比必须用同一个配对方法**，否则会把这 +13% 与 DVFS 的 −47% 混在一起。

**测试环境（同一台机器，全部数据来自这台机器，不允许跨机对比）**

| 项 | 值 |
|---|---|
| 机器 | Apple **Mac Studio**（`Mac16,9`） |
| CPU | **Apple M4 Max**，14 核（10 性能核 + 4 能效核） |
| 内存 | **36 GB**（`38654705664` 字节） |
| 磁盘 | 内置 SSD（`Apple Fabric`，`/dev/disk3s5`）；语料在 `/tmp`（同一块盘） |
| OS | **macOS 27.0.1**（`Darwin 27.0.0 arm64 T6041`） |
| Python | **3.11.15**（`/Users/samw.stu/.local/bin/python3.11`，Clang 22.1.1） |
| Python 依赖 | fastapi 0.136.1 / uvicorn 0.47.0 / httpx 0.28.1 / aiosqlite 0.22.1 / Pillow 12.2.0；**`uvloop` 与 `httptools` 未安装**（见 §11） |
| ffmpeg / ffprobe | **9.0.2**（Homebrew `9.0.2_1`） |
| Node / 前端 | Node **v26.11.1**、npm 11.20.0、vite **6.4.3**、Lighthouse **13.5.0**、本机 Google Chrome |
| 机器负载 | 测量期间 `load average` 在 **2.3–11.5** 之间波动（本机有其它 agent 与桌面程序在跑）。指标 4 的最终一轮（§5.2）三组都在 **2.66–3.82**，同一次采样内 C 与 D 的 load 差 ≤ **0.40**（脚本已逐组记录 `loadavg`） |

---

## 1. 方法总述（先读这一节，再看数字）

### 1.1 服务怎么起

```bash
cd backend
DATA_DIR=/tmp/a8-data-<run> MEDIA_ROOT=<corpus> AUTH_USER=... AUTH_PASS=... \
SCAN_ON_STARTUP=false FILE_WATCHER_ENABLED=false TZ=UTC PYTHONPATH=. \
python3.11 -m uvicorn app.main:app --host 127.0.0.1 --port <high> --log-level warning --no-access-log
```

- `DATA_DIR` / `MEDIA_ROOT` / `AUTH_USER` / `AUTH_PASS` 全部走环境变量，**没有任何凭据进仓库文件**；
  报告里也不出现真实口令（采样脚本默认的 `a8perf` 只存在于 `/tmp`）。
- `SCAN_ON_STARTUP=false`：启动时不自扫描，否则冷启动时间会混入扫描。
- 除"常驻内存"一项外全部 `FILE_WATCHER_ENABLED=false`：`watchfiles` 的 `awatch` 会额外占
  CPU 与内存，还会与扫描抢文件系统。常驻内存项**按生产默认打开**，因为那是它的真实值。
- 主仓库 `data/` 未被写入：每轮都用 `/tmp/a8-data-*`，测完删除。

### 1.2 "冷缓存"只能做到"新进程 + 空数据库"

08 §5 要求"冷缓存"。macOS 清文件页缓存需要 root，实测：

```
$ purge
Unable to purge disk buffers: Operation not permitted
```

所以本报告的"冷"定义为：

- **冷缓存扫描** = 全新服务进程 + 全新空 `data_dir`（`movies` 表 0 行）的第一次 `GET /api/scan`。
  文件页缓存是否命中由系统决定，**不能声称是真正的冷盘读**。
- **热缓存扫描** = 同一进程、同一 `data_dir`（已有 10000 行，页缓存已被上一次扫描填满）再次扫描。

两者只差 0.37 s（21.92 vs 22.29 s），说明这项成本几乎全在 CPU 侧（§4 的 profile 证据）。

### 1.3 不联网（红线 13）是怎么落实的

`fixtures/upstream/`（A7 交付）有 48 条录制。冻结的 Python 在 `tmdb.py` / `bangumi.py` /
`javdb.py` / `config.py` 四处各自 `httpx.AsyncClient(...)`，没有可注入 transport 的入口。
因此本卡新增 `tools/golden/a8_replay_server.py`：**在导入 uvicorn 之前**把
`httpx.Client` / `AsyncClient` 换成 A7 的回放实现，再 `guard_offline()` 把 `socket.connect`
换成抛错，然后启动 `app.main:app`。该进程**物理上无法联网**，任何未录制的 URL 都以
`OfflineMissError` 失败。

实测证据：

```
$ # 故意把库刮削器设成最容易触网的 auto，扫 600 个文件夹
$ grep -c "没有录制\|OfflineMissError" /tmp/a8-logs/verify2.log
2400
$ lsof -p $(pgrep -f "a8_replay_server.py --port 28701") -a -i | grep -v "127.0.0.1\|localhost"
（无输出 = 除 localhost 监听外没有任何外部连接）
```

**诚实记录：开发中确实有两次采样被污染，都作废重测了。**

1. `perf_rss_bench.py` 第一版把 `library_settings` 的写入放到了扫描**之后**，于是默认 `auto`
   刮削在扫描后启动，日志里出现 `HTTP Request: GET https://api.bgm.tv/v0/subjects/320354 "HTTP/1.1 200 OK"`。
   发现后立即 kill、改为"先设 `scraper=none` 再扫描 + 一律用回放服务器启动"，**从头重跑**。
2. `perf_scan_bench.py --mode abba` 第一版也是同样的顺序错误，导致 B 段里混进了 24 秒刮削期
   （p50 从 5.2 ms 抬到 27 ms）。那一版数据（`scan-abba2.json`）**整份作废**，
   §5 引用的是修正后的 `scan-interference.json`。

这不是"没影响"的免责，而是"数据已作废重测"的记录：被污染的运行与最终运行是不同文件，
报告里每个数字都能对应到 `/tmp/a8-results/` 下的具体 JSON。

### 1.4 压测工具（本机没有 oha / wrk / hyperfine）

```
$ for t in oha wrk hyperfine ab vegeta hey; do printf "%s: " $t; command -v $t || echo MISSING; done
oha: MISSING        wrk: MISSING     hyperfine: MISSING
ab: /usr/sbin/ab    vegeta: MISSING  hey: MISSING
```

`ab` 存在但**只有固定并发、没有速率控制**，做不了"50 rps"这种指定速率的场景。所以本卡自己写了
Python 压测器（`tools/golden/perf_bench.py` 等 7 个脚本），只依赖标准库 + 仓库本来就有的 `httpx`，
不引入新依赖。**限制必须读：**

1. **闭模型 + 令牌桶**：worker 数固定，发送按 `1/rps` 节拍。服务端顶不住时实测 rps 会低于目标；
   脚本每次都会打印 `actual_rps`。本报告引用的每组数据都 ≥ **49.65 rps**（§5 全部 ≥ 49.99），
   没有靠牺牲 rps 换低延迟。
2. **复用连接**：worker 共享一个 `httpx.AsyncClient`，池上限 `concurrency + 8`，与 `oha`/`wrk`
   默认行为一致。**延迟数字不含 TCP 建连**。
3. **延迟是客户端观测**：发送→响应体读完，含 uvicorn 网络栈与客户端协程调度。
   `p50`/`p95` 用线性插值分位数（与 numpy 默认一致）。
4. **客户端与服务同机**，争抢 14 个核。这符合 08 §5 的"同机"要求，但绝对延迟会比"客户端在另一台"
   时偏高——只要 Rust 版用同一脚本同一参数，这个偏差在对比时抵消。
5. **`/api/scan/status` 轮询节流到 4 Hz**：第一版 2 ms 查一次状态，那本身就是额外压测。
6. **RSS 用 `ps -o rss=`（KB）逐进程累加**；线程数 macOS 用 `ps -M <pid> | wc -l - 1`。
   两者都是原生工具（本机**没有安装 `psutil`**）。

### 1.5 语料从哪来（A4 生成器确实没有批量模式）

A4 的 `rust/tools/fixture-gen/generate.py` 只生成"各类测试文件各一份"的 47 个文件
（`lanes/A/A4.md` §2.6 原话：**"当前没有实现批量模式"**，并明确说这是 A8 的输入）。
本卡新增 `tools/golden/perf_corpus.py` 补上批量模式，但**不重新发明媒体文件**：

```
$ python3.11 tools/golden/perf_corpus.py --out /tmp/a8-corpus/10k --files 10000
perf-corpus: 生成完成 files=10000 dirs=12518 bytes=138170000 largest=13817
             placement={'copy': 10000} tree_sha256=dbcf8ec95e105b17... elapsed=5.576s

$ python3.11 tools/golden/perf_corpus.py --out /tmp/a8-corpus/10k-b --files 10000
perf-corpus: 生成完成 ... tree_sha256=dbcf8ec95e105b17...   ← 同 --files/--seed 逐字节可复现

$ stat -f "%m %N" /tmp/a8-corpus/10k/Library /tmp/a8-corpus/10k/Library/Movies
1577836800 /tmp/a8-corpus/10k/Library
1577836800 /tmp/a8-corpus/10k/Library/Movies
```

- 媒体源取 A4 已生成的最小 mkv（`沙丘 Dune (2021) - 2160p.mkv`，13,817 B，hevc+eac3+内嵌 srt），
  复制成 1 万份。**语料全在 `/tmp`，不提交**；`fixtures/` 与主仓库 `data/` 都没被写过。
- 单文件 13,817 B < 1 MiB（红线 12）。整树 138 MB / 12,518 个目录。
- 布局按 `scan_media` 的真实遍历路径组织：
  `Library/Movies|电影/<year>/<title> (<year>) [00001]/…`、
  `Library/Series|剧集/<show> [00002]/Season N/…`、`Library/Anime|新番/<group> <title> [00003]/…`、
  `Library/JAV/<CODE> [00004]/…`，含 CJK 路径。
- **全部内容放在 `Library/` 一个一级目录下**：`settings.get_all_media_roots()` 把 `MEDIA_ROOT`
  的每个一级子目录当成一个 media_root，分散会让"一次扫描"变成 7 次（第一版就是这样）。
- **一个文件 = 一个文件夹**：10000 个文件正好 10000 个 `folder_levels`，
  所以"扫描 1 万文件"与"刮削 1 万文件夹"用同一份语料。
- mtime 全部固定为 `1577836800`（与 A4 一致）：`scanner.py:181` 用**目录** mtime 推导
  `created_at`，不固定就会随生成时刻漂移。

### 1.6 三份语料的指纹（便于别人核对"是不是同一份"）

| 语料 | 用途 | files | dirs | bytes | `tree_sha256`(前 16) |
|---|---|---|---|---|---|
| `/tmp/a8-corpus/10k` | 指标 2 / 3 / 4 | 10000 | 12518 | 138,170,000 | `dbcf8ec95e105b17` |
| `/tmp/a8-corpus/scrape-600` | 指标 5 | 600 | 613 | 8,290,200 | `5ddcb2012f06ec2a` |
| `/tmp/a8-corpus/transcode` | 指标 6 | 20 | 38 | 1,465,426,500 | `bc55d824dba58f2f` |

A4 夹具指纹（rebase 后跑 `--restore-mtimes` 复原）：
`fixtures/media/MANIFEST.json` = `d78b5e540db1e18edf72c6656394fb5e1e67db0dbae466a7331ba28c26844532`。

---

## 2. 指标 1：冷启动到 `/api/health` 返回 200（10 次）

```bash
$ python3.11 tools/golden/perf_bench.py cold-start --repeat 10 --gap 1 \
    --port 28340 --data-dir /tmp/a8-data-coldstart --media-root /tmp/a8-corpus/10k
  run 00: 0.285s（健康检查通过后 RSS=57.36 MB, threads=2）
  run 01: 0.229s（RSS=58.0 MB, threads=2）
  run 02: 0.250s（RSS=57.98 MB, threads=2）
  run 03: 0.272s（RSS=58.31 MB, threads=2）
  run 04: 0.237s（RSS=57.92 MB, threads=2）
  run 05: 0.234s（RSS=58.09 MB, threads=2）
  run 06: 0.235s（RSS=58.2 MB, threads=2）
  run 07: 0.283s（RSS=58.31 MB, threads=2）
  run 08: 0.463s（RSS=58.41 MB, threads=2）
  run 09: 0.437s（RSS=58.58 MB, threads=2）
  "median": 0.261046146042645,
  "p95": 0.4511185999843292,
```

| 统计量 | 值 |
|---|---|
| 采样数 | 10 |
| **中位数** | **0.261 s** |
| p95 | 0.451 s |
| 最小 / 最大 | 0.229 s / 0.463 s |
| 就绪时 RSS | 57.4–58.6 MB |
| 就绪时线程数 | 2 |

**口径与限制（这一项与 08 §5 原文有偏差，必须知道）**

- 08 §5 原文是"从 `docker run` 开始计时"。本机有 Docker（`docker info` 通过）但**没有本仓库镜像**
  （`docker images` 里只有与本项目无关的 `tone-music-local`、`new-api-tree` 等）。构建一次镜像要拉
  基础镜像 + 装 ffmpeg/字体，属于发布资产层面，不在 A8 的可修改范围。
- 因此本项测的是**进程启动**：`Popen()` 返回 → `/api/health` 首次 200，`perf_counter()` 计时、
  2 ms 轮询。**这个数字不能与任何 Docker 冷启动数字相加或比较。未完成项见 §9.1。**
- 每次都是空 `data_dir`，所以 10 次都包含 `init_db()` 的首次建表。
- run 08/09（0.463 / 0.437 s）出现在负载尖峰时段（当时 `load average` ≈ 11），p95 因此被抬高。

---

## 3. 指标 2：常驻内存（空闲 5 分钟后所有进程 RSS 之和）

```bash
$ python3.11 tools/golden/perf_rss_bench.py --repeat 5 --idle 300 --port 28810 \
    --out /tmp/a8-results/rss.json
  采样 00: 已扫描 10000 行，扫完 RSS=82.30 MB，空闲 300s…
  采样 00: RSS=46.77 MB  threads=6 procs=1
  采样 01: 扫完 RSS=80.27 MB …  采样 01: RSS=34.80 MB  threads=6 procs=1
  采样 02: 扫完 RSS=79.31 MB …  采样 02: RSS=80.02 MB  threads=6 procs=1
  采样 03: 扫完 RSS=81.11 MB …  采样 03: RSS=80.78 MB  threads=6 procs=1
  采样 04: 扫完 RSS=80.59 MB …  采样 04: RSS=81.30 MB  threads=6 procs=1
```

| 统计量 | 值 |
|---|---|
| 采样数 | 5 |
| **中位数** | **80.02 MB** |
| p95 | 81.20 MB |
| 最小 / 最大 | 34.80 MB / 81.30 MB |
| 进程数 / 线程数 | 1 / 6 |
| 扫描刚结束时 RSS | 79.31–82.30 MB |

**为什么 min 是 34.8 MB（必须读）**

5 次里 2 次（run 0、1）空闲后掉到 46.77 / 34.80 MB，另 3 次停在 80 MB。这是 macOS 的
memory compressor / 页回收在空闲时把 SQLite page cache 换出后的差异，不是 Python 侧的泄漏或释放：
同一次运行内的 5 分钟曲线**是平的**（见下），所以 80 MB 是"未被回收时的稳定值"，
34.8 MB 是"被回收后的下限"。报告取中位数 80.02 MB；只引 min 会低估一半。

同一次运行内的 RSS 曲线（扫完 1 万行后每 30 s 采样）：

```
startup      rss=  59.27MB threads=2 procs=1
after-scan   rss=  78.05MB threads=3 procs=1
idle+30s     rss=  78.05MB threads=3 procs=1
idle+60s     rss=  78.05MB threads=3 procs=1
idle+120s    rss=  78.05MB threads=3 procs=1
idle+180s    rss=  78.05MB threads=3 procs=1
idle+240s    rss=  78.05MB threads=3 procs=1
idle+300s    rss=  78.05MB threads=3 procs=1
```

**口径**

- "所有进程 RSS 之和" = 主进程 + 全部子孙进程（`ps -axo pid=,ppid=,rss=` 递归建树）。
  本项运行时是 1 个进程；**Rust 版是多进程，进程数必须一起报**，否则对比失真。
- 采样前先扫 1 万文件入库，所以 RSS 包含真实 SQLite page cache 与扫描后的状态。
- 每轮取两次采样（间隔 2 s）的较大值，避免恰好落在 gc 之后。
- 本项**打开文件监视线程**（生产默认 `FILE_WATCHER_ENABLED=true`）。如果为了压低 Python 数字
  而关掉它，对比就不公平。

---

## 4. 指标 3：扫描 1 万文件的耗时（冷 / 热各 5 次）

```bash
$ python3.11 tools/golden/perf_scan_bench.py --mode scan --repeat 5 --port 28620 \
    --out /tmp/a8-results/scan-scan.json
  采样 00: 冷=21.52s 热=[22.305] total=10000 RSS=63.06MB
  采样 01: 冷=21.92s 热=[21.15]  total=10000 RSS=60.14MB
  采样 02: 冷=22.15s 热=[22.289] total=10000 RSS=64.58MB
  采样 03: 冷=21.93s 热=[22.478] total=10000 RSS=68.67MB
  采样 04: 冷=21.77s 热=[21.651] total=10000 RSS=65.42MB
```

| 口径 | 中位数 | p95 | 最小 / 最大 | 采样数 | 扫到行数 |
|---|---|---|---|---|---|
| **冷缓存**（新进程 + 空库） | **21.92 s** | 22.10 s | 21.52 / 22.15 s | 5 | 每次 10000 |
| **热缓存**（同进程再扫一次） | **22.29 s** | 22.44 s | 21.15 / 22.48 s | 5 | 每次 10000 |

折算：约 **456 文件/秒**（冷）、**449 文件/秒**（热）。

**这项成本在哪里（profile 证据，不是猜测）**

对 2500 个文件夹的 `JAV/` 子树做 `cProfile`：

```
         100560051 function calls in 44.954 seconds
   ncalls  tottime  cumtime  function
        1    0.128   44.954  scanner.py:83(scan_media)
     6480    0.023   40.816  services/folders.py:53(find_cover_recursive)
    12960    0.073   40.719  services/folders.py:41(find_cover)
    32400    0.844   39.558  pathlib.py:940(glob)
    32400   32.827   38.495  pathlib.py:353(_select_from)     ← glob 内部的正则遍历
 84000240    5.150    5.150  re.Pattern.fullmatch              ← 8400 万次 fullmatch
```

`find_cover(folder)` 对**每个目录**做两次 `glob("*.jpg")` / `glob("*.png")`，`find_cover_recursive`
还沿父链重复；`pathlib.glob` 的 `_select_from` 内部逐条 `fullmatch`，在扫描中占
**累计时间约 86%**。这是 Python 实现的结构性成本——但**本卡只记录事实，不构成优化建议**，
`backend/app/**` 在冻结期内也不会被改动。

**热缓存为什么没有更快**

"热"在 Python 侧只在 `_external_audio_cache`，TTL 是 **5 秒**（`subtitles.py:63`），
两次扫描间隔远超 TTL，缓存全部失效；页缓存虽命中，但如上所述成本主要在 CPU。
所以热 ≈ 冷是**预期结果**，不是测量错误。**这对后续对比很重要**：Rust 版如果实现了真缓存，
热扫描会更快，但那时比的就不是同一件事了（§9.4 记录了这个口径缺口）。

---

## 5. 指标 4：扫描期间的读延迟 —— 本次重构最主要的预期收益指标

### 5.1 先看一个反直觉现象（这是本卡最重要的产出）

第一版按 08 §5 的字面意思测"扫描期间 vs 空闲"，结果是**扫描期间更快**：

```
  采样 00: rps=50.0  p50=1.85ms p95=7.35ms  samples=1155 window=23.093s
  （另一轮热扫描：p50=5.22ms p95=6.31ms，n=1155）
$ # 空闲基线（不扫描、库已满）：
  采样 00: rps=50.0  p50=8.61ms p95=11.39ms samples=1500 window=30.002s
```

照字面理解会得出"扫描让读变快"这种荒谬结论。为搞清楚，做了两组对照实验
（`tools/golden/perf_dvfs_control.py`）：

**对照 1：只烧 CPU，不做任何 I/O**

```
$ python3.11 tools/golden/perf_dvfs_control.py --repeat 3 --window 12 --port 28980
  round 0 idle               p50=  8.59ms p95= 11.25ms n=600 rps=49.99
  round 0 idle+6cpu          p50=  4.94ms p95=  5.63ms n=600 rps=50.0
  round 0 idle-again         p50=  8.67ms p95= 11.31ms n=600 rps=49.99
  round 0 idle+caffeinate    p50=  8.52ms p95= 10.47ms n=600 rps=49.99
  round 1 idle               p50=  8.47ms p95= 10.63ms ...
  round 1 idle+6cpu          p50=  4.91ms p95=  5.66ms ...
  round 1 idle-again         p50=  8.67ms p95= 11.50ms ...
  round 2 idle               p50=  8.42ms p95= 10.31ms ...
  round 2 idle+6cpu          p50=  4.90ms p95=  5.58ms ...
  round 2 idle-again         p50=  8.60ms p95= 11.29ms ...

  组               p50 中位数
  idle            8.47 ms
  idle+6cpu       4.91 ms   ← 什么都没做，只是烧了 6 个 yes
  idle-again      8.67 ms   ← 可逆
  idle+caffeinate 8.41 ms   ← 排除 App Nap
```

**对照 2：烧机数量扫描**

```
burners=0: p50=  8.59 p95= 11.62 n=500
burners=1: p50=  4.53 p95=  5.39 n=500   ← 1 个就够拉满频率
burners=2: p50=  4.70 p95=  5.57 n=500
burners=4: p50=  4.80 p95=  5.44 n=500
burners=6: p50=  4.90 p95=  5.51 n=500
during scan: p50=  5.17 p95=  6.15 n=829
```

**结论：这是 macOS 的 DVFS。** 空闲时 CPU 降频，单请求的服务端处理跑在低频上，
所以 8.6 ms；只要有一个线程在烧 CPU，频率被拉满，同样的工作量变成 4.5 ms。
`caffeinate` 组排除了 App Nap 这一替代解释（8.41 vs 8.47，无差异）。
**8.6 → 4.5 是 +90% 的"改善"，但它来自频率，不来自任何后端行为。**

这也解释了扫描期间为什么是 5.1 ms：`scan_media` 跑在 `asyncio.to_thread` 里占满一个核，
频率被拉满，于是读路径跟着变快——**扫描自己的开销抵消了它带来的频率收益**。

### 5.2 频率配对后的真实干扰（5 次采样）

要回答"扫描到底让读慢了多少"，必须把频率这一项控制住。
`tools/golden/perf_scan_interference.py` 在**同一进程、同一库、同一 50 rps** 下测四组，
并把每组的 `load average` 一并记录（下表是**最终一轮**，三组 load 都在 2.66–3.82）：

| 组 | 说明 | 用途 |
|---|---|---|
| **A. 纯空闲** | 库已满 1 万行、不扫描、不烧机 | 08 §5 字面要求的"空闲基线" |
| **C. 频率配对** | 空闲 + **1 个 `yes`**（只拉频率，不做任何 I/O / GIL 竞争） | 真正的对照组 |
| **D. 扫描期间** | 真正扫 1 万文件（`scan_media` + 10000 次 `upsert_movie`） | 被测量 |
| E. 扫描后空闲 | 确认可逆 | 验证 |

```bash
$ python3.11 tools/golden/perf_scan_interference.py --repeat 5 --window 20 --port 29020 \
    --out /tmp/a8-results/scan-interference-load.json
  采样 00: 空闲 8.63ms | 频率配对 4.55ms | 扫描期 5.12ms | 净干扰 +0.57ms (p95 5.47→6.09) | 扫 22.77s
  采样 01: 空闲 8.67ms | 频率配对 4.55ms | 扫描期 5.11ms | 净干扰 +0.56ms (p95 5.57→6.03) | 扫 22.74s
  采样 02: 空闲 8.66ms | 频率配对 4.58ms | 扫描期 5.12ms | 净干扰 +0.54ms (p95 5.52→6.03) | 扫 22.81s
  采样 03: 空闲 8.63ms | 频率配对 4.56ms | 扫描期 5.15ms | 净干扰 +0.59ms (p95 5.44→6.17) | 扫 22.85s
  采样 04: 空闲 8.57ms | 频率配对 4.55ms | 扫描期 5.12ms | 净干扰 +0.57ms (p95 5.41→6.13) | 扫 22.91s
{
  "a_idle_p50": 8.63,
  "c_freq_matched_p50": 4.55,
  "d_during_scan_p50": 5.12,
  "delta_p50_ms": 0.57,
  "delta_p95_ms": 0.62,
  "ratio_p50": 1.13
}
```

| 组 | p50 中位数 | p95 中位数 | 5 次 p50 原始值 | 采样数 | 实测 rps | load（5 次） |
|---|---|---|---|---|---|---|
| **A. 纯空闲** | 8.63 ms | 11.39 ms | 8.63 / 8.67 / 8.66 / 8.63 / 8.57 | 5 | 49.99–50.01 | 2.87–3.50 |
| **C. 频率配对对照** | **4.55 ms** | **5.47 ms** | 4.55 / 4.55 / 4.58 / 4.56 / 4.55 | 5 | 49.99–50.01 | 2.82–3.82 |
| **D. 扫描期间** | **5.12 ms** | **6.09 ms** | 5.12 / 5.11 / 5.12 / 5.15 / 5.12 | 5 | 49.99–50.02 | 2.66–3.79 |
| **D − C（净干扰）** | **+0.57 ms（+13%）** | **+0.62 ms** | +0.57 / +0.56 / +0.54 / +0.59 / +0.57 | 5 | — | — |
| E. 扫描后空闲 | 8.63 ms | ~11.4 ms | — | 5 | 49.99–50.01 | — |

- 每次扫描都扫到 **10000 行**（`scan_total` 全部 10000），扫描窗口 **22.74–22.91 s**。
- 每个采样内 D 组有 1137–1146 个请求落在扫描窗口内（rps 50 × ~22.8 s）。
- 预热扫描（同进程先扫一遍把库填满）耗时 **19.83–19.98 s**，与 §4 的冷扫描一致，
  说明"带 50 rps 负载的扫描"比裸扫描慢约 **2.9 s（+15%）**——这是另一个可引用的基线事实。
- 同一次采样内 C 与 D 的 `loadavg[0]` 最大差 **0.40**（run4：2.82 vs 2.66），run0–run3 都在 0.5 以内；
  这不能完全排除后台任务的残余影响，所以结论用 5 次的中位数而不是单次。
  这也意味着 **+0.57 ms 是"这台机器、这个负载水平"下的估计**，不是理论值。

### 5.3 本节的结论（只描述基线）

> 冻结的 Python 后端在"1 万文件扫描 + 50 rps 读 `/api/movies`"下：
> **频率配对后净干扰 = p50 +0.57 ms、p95 +0.62 ms（+13%）；扫描本身慢 15%（19.9 s → 22.8 s）。**
> 这组数字是本次重构最主要的预期收益指标的**基线**，不是"已经足够好"的结论。
> **绝对数字（5.1 ms / 8.6 ms）不要跨机比较**，因为每台机器的频率曲线不同。

### 5.4 这一项的口径缺口（如实标注）

08 §5 只要求"扫描进行中，对 `/api/movies` 施加 50 rps，测 p50 和 p95"，
没规定对照组怎么选。本卡发现"空闲 vs 扫描"这个朴素对照会被 DVFS 完全反转，
于是加了频率配对。**但配对本身也是人工构造**：一个 `yes` 进程只代表"CPU 处于高频"，
不等于扫描时真实的占用形态（多线程 + syscall + SQLite 写）。
更严格的做法是 `sudo powermetrics` 或 `taskpolicy` 钉频率，本机没有 sudo 权限（§9.2）。

---

## 6. 指标 5：刮削吞吐（回放上游、不限速，每分钟完成的文件夹数）

```bash
$ python3.11 tools/golden/perf_scrape_bench.py --repeat 5 --port 28652 --out /tmp/a8-results/scrape.json
  采样 00: 扫描请求 3.11s（纯扫描 0.50s） 完成 600/600 成功=600 失败=0 → 13811.4 文件夹/分钟
  采样 01: 扫描请求 3.14s（纯扫描 0.48s） 完成 600/600 成功=600 失败=0 → 13542.2 文件夹/分钟
  采样 02: 扫描请求 3.11s（纯扫描 0.49s） 完成 600/600 成功=600 失败=0 → 13735.9 文件夹/分钟
  采样 03: 扫描请求 3.10s（纯扫描 0.49s） 完成 600/600 成功=600 失败=0 → 13755.3 文件夹/分钟
  采样 04: 扫描请求 2.93s（纯扫描 0.48s） 完成 600/600 成功=600 失败=0 → 14715.8 文件夹/分钟
  "median": 13755.303153101466, "p95": 14534.933789353223
```

| 统计量 | 值 |
|---|---|
| 采样数 | 5 |
| **中位数** | **13,755 文件夹/分钟**（≈ 229 文件夹/秒） |
| p95 | 14,535 文件夹/分钟 |
| 最小 / 最大 | 13,542 / 14,716 |
| 完成率 | 每次 600/600，`success=600 failed=0 skipped=0` |
| 并发上限 | `scrape_concurrency_per_library=128`、`scrape_global_concurrency=128`、`scraper_api_concurrency=128` |
| 网络 | A7 回放 + `MT_NET_OFFLINE=1` + `guard_offline()` |

**口径**

- 语料 `perf_corpus.py --kind scrape`：600 个文件夹，**每个都能命中回放表**。
  这一点花了两轮才对：第一版混了 `[tmdbid=tv:1399]`，实测每次 200/600 失败——
  `tmdb_movie` 会把这个 token 当成 **movie id 1399** 去查 `/movie/1399`，而 tape 里只有 `/tv/1399`。
  逐条排查后改成 `[imdbid-tt0133093]` 单一形态（`/find/tt0133093` → `/movie/603` →
  海报 `/w500/eMurN09…jpg` 全链路都有录制）。**成功/失败在报告里始终分开报，没有把 failed 当成功。**
- "文件夹/分钟" = `/api/scan/status` 的 `done` ÷ **刮削阶段**墙钟时间。
  `GET /api/scan` 内部是 `scan_media` → `upsert` → `scrape_for_library` 两段，
  所以先用同语料 `scraper=none` 单独量"纯扫描"（0.48–0.50 s）再从总耗时扣减。
- **不限速**：三个并发参数全部 128，过程中没有任何 `sleep`。Javdatabase 的 3 s 内部间隔
  属于内部策略，本项语料不含 javdatabase 文件夹，不涉及。
- **回放只有 48 条录制的限制**：这是"回放命中率 100%、但上游响应集合很小"的吞吐，
  衡量的是**本地处理管线**（并发调度、SQLite 写入、海报解码/落盘），不是真实网络条件下的刮削速度。
  08 §5 原文就是"回放上游、不做限速"，口径一致；但**它不能乘以真实网络的命中率**。

---

## 7. 指标 6：转码并发（10 路，CPU / 线程数 / RSS）

```bash
$ python3.11 tools/golden/perf_transcode_bench.py --repeat 5 --hold 20 --port 28660
  采样 00: 10 路 10/10 成功 RSS峰=2084.66MB 线程峰=783 ffmpeg峰=10 CPU=2.67核 字节=1502602085
  采样 01: 10 路 10/10 成功 RSS峰=2127.02MB 线程峰=783 ffmpeg峰=10 CPU=2.82核 字节=1583792466
  采样 02: 10 路 10/10 成功 RSS峰=2080.78MB 线程峰=783 ffmpeg峰=10 CPU=3.82核 字节=1354819756
  采样 03: 10 路 10/10 成功 RSS峰=2047.91MB 线程峰=783 ffmpeg峰=10 CPU=3.75核 字节=1447028978
  采样 04: 10 路 10/10 成功 RSS峰=2055.92MB 线程峰=783 ffmpeg峰=10 CPU=4.30核 字节=1527241597
```

| 指标 | 中位数 | p95 | 最小 / 最大 |
|---|---|---|---|
| **RSS 峰值**（整棵进程树） | **2,081 MB** | 2,119 MB | 2,048 / 2,127 MB |
| **线程数峰值** | **783** | 783 | 783 / 783（5 次完全一致） |
| **ffmpeg 子进程峰值** | **10** | 10 | 10 / 10 |
| CPU（整棵树，按核计） | 3.75 核 | — | 2.67 / 4.30 核 |
| 成功路数 | 10/10（每次） | — | — |

**线程数与内存的归因（本项最关键的一条，必须读）**

783 个线程里 **770 个是 ffmpeg 自己的**，Python 主进程只有 13 个：

```
$ # 10 路转码进行中，逐进程采样
{"procs": 11, "rss_kb": 1987392, "rss_mb": 1940.81, "threads": 783, "ffmpeg_procs": 10}
6128  13 threads   75 MB  python3.11     ← 服务主进程
6132  77 threads  184 MB  ffmpeg
6134  77 threads  186 MB  ffmpeg
...（共 10 个 ffmpeg，每个 77 线程、184–187 MB）
```

所以"Rust 不应为每路转码占用一个线程"这句话在 Python 这边**本来就已经成立**：
Python 为每路转码占的只是 1 个 asyncio 协程 + 1 个 `subprocess.Popen` 的管道读取
（`stream.py:iter_transcode` 里 `proc.stdout.read(1MB)` 是阻塞调用，跑在 `StreamingResponse`
的同步迭代里，uvicorn 用线程池承接）。真正的线程大户是 **ffmpeg 本身**（77 线程 / ~185 MB），
这部分在 Rust 版里同样存在，因为转码本来就交给外部 ffmpeg。

**因此本项的对比价值**：Rust 版如果也用外部 ffmpeg，这 783 线程 / 2 GB RSS 基本会复现；
只把外框从 Python 换成 Rust，这一项不会有数量级变化。**不要用这一项论证 Rust 的收益。**

**口径与限制**

- 语料：20 个 **120 秒 / 720p / h264+aac** 的 mp4。**A4 的夹具只有 2 秒**，2 秒的文件转码会
  瞬间结束、凑不出 10 路并发（第一版实测 `ffmpeg峰=0`、`threads峰=13`），所以这一项专门生成
  了更长的媒体源（A4 的生成器只做"各类测试文件各一份"，长时长样本属本项自建输入）。
- 每路 `?transcode=full&start=<offset>`，`hold=20 s`，读到 20 秒数据后主动断开；
  断开时 `stream.py:_kill_proc` 会对整个进程组 `SIGTERM` 再 `wait(2)`。
- RSS / 线程数按**整棵进程树**每 0.5 s 采样一次，取峰值。CPU 用 `ps -o time=` 两次差分
  除以墙钟时间，单位"核"，**包含 ffmpeg 子进程**。

---

## 8. 指标 7：首屏（FCP / LCP / 主包 gzip）

```bash
$ python3.11 tools/golden/perf_firstpaint_bench.py --repeat 5 --port 28730 \
    --out /tmp/a8-results/firstpaint.json
  采样 00: FCP=1088ms LCP=1135ms SI=1088ms TBT=0ms score=0.95
  采样 01: FCP=1082ms LCP=1130ms SI=1082ms TBT=0ms score=0.96
  采样 02: FCP=1083ms LCP=1130ms SI=1083ms TBT=0ms score=0.95
  采样 03: FCP=1042ms LCP=1130ms SI=1042ms TBT=0ms score=0.96
  采样 04: FCP=1087ms LCP=1135ms SI=1087ms TBT=0ms score=0.95
```

| 指标 | 中位数 | p95 | 最小 / 最大 | 采样数 |
|---|---|---|---|---|
| **FCP** | **1,083 ms** | 1,088 ms | 1,042 / 1,088 ms | 5 |
| **LCP** | **1,130 ms** | 1,135 ms | 1,130 / 1,135 ms | 5 |
| Speed Index | 1,083 ms | 1,088 ms | 1,042 / 1,088 ms | 5 |
| TBT | 0 ms | 0 ms | 0 / 0 | 5 |
| Performance score | 0.95–0.96 | — | — | 5 |

**首屏主包体积（gzip -9）**

| 文件 | 原始 | gzip | 说明 |
|---|---|---|---|
| `assets/index-dg39QSwx.js` | 938,610 B | **249,408 B** | 入口 JS，首屏必下 |
| `assets/index-CLi3Q1ED.css` | 107,272 B | **19,433 B** | 入口 CSS |
| **首屏合计** | 1,045,882 B | **268,841 B** | — |
| `assets/three.module-BTt32e3U.js` | 732,833 B | 187,432 B | **懒加载**，播放页才用 |
| `assets/subtitles-octopus-worker-*.js` | 413,023 B | 112,853 B | 懒加载 |
| `assets/subtitles-octopus-worker-*.wasm` | 2,280,984 B | 944,822 B | 懒加载 |

（`gzip -9` CLI 给 249,426 / 19,452，Python `gzip.compress(...,9)` 给 249,408 / 19,433，
差 18–19 字节来自 gzip 头里的 mtime/filename 字段。表里用 Python 的值，脚本可复现。）

**口径与限制**

- 本机**没有 `lighthouse` CLI、没有 chromium**，但有 Google Chrome。所以用 **Lighthouse 的
  Node API** 驱动本机 Chrome，配置用 Lighthouse 自带的 `core/config/desktop-config.js`
  （`formFactor=desktop`、`screenEmulation 1350×940`、桌面默认 throttling），只跑 `performance`。
  Lighthouse 13.5.0 + `chrome-launcher` 装在 **`/tmp/a8-tools`（不进仓库）**。
- 前置：`frontend/dist` 已构建（`cd frontend && NODE_ENV=development npm ci --legacy-peer-deps &&
  npm run build`；Node 26.11.1 / vite 6.4.3）。`dist` 被 `.gitignore` 覆盖，不提交。
  （注意 `NODE_ENV=production` 会让 `npm ci` 省掉 devDependencies、`vite` 装不上；
  本机环境变量就是 `production`，第一版因此只装了 17 个包。）
- 被测页面是**真实后端**（回放服务器）返回的 SPA，库已扫满 1 万行，所以首页 `/api/movies`
  拿到的是"有数据"的真实响应，不是空库骨架。
- **TBT=0、LCP≈FCP** 说明首屏几乎全被 JS 执行占据（入口 249 KB gzip / 1 MB 原始 JS 需解析）。
- 08 §5 写的是"对比改造前后"，本卡只有**改造前**这一点（§9.3）。

---

## 9. 未完成项（如实列出）

### 9.1 docker 冷启动（指标 1 的口径缺口）

08 §5 要求"从 `docker run` 开始计时"。本机有 Docker 但**没有本仓库镜像**，构建镜像属于发布资产层面、
不在 A8 可修改范围（且构建过程本身不受控）。本报告测的是**进程启动**（0.261 s 中位数），
**不能与任何 Docker 冷启动数字直接比较**。
建议：由 G 阶段在已有镜像上补测 10 次，或由用户授权 A8 构建一次本地镜像。

### 9.2 频率配对是人工构造的（指标 4 的口径缺口）

§5.2 的 C 组用 1 个 `yes` 进程拉频率，这是"CPU 高频"的近似，不等于扫描时真实的
占用形态（多线程 + syscall + SQLite 写）。更严格的做法需要 `sudo powermetrics` 或
`taskpolicy` 钉频率，本机无 sudo 权限（`sudo -n true` 要求密码）。
**建议**：门槛报告阶段由有 sudo 的机器补一组"钉频率"的对照，或至少在对比约定里坚持
"用同一个配对脚本"（§10 已写入）。

### 9.3 首屏的"改造前后对比"（指标 7 的后半句）

08 §5 要求"对比改造前后"。改造后的前端还没做（F 车道），所以本卡只有改造前这一点。

### 9.4 扫描耗时缺一个"A4 原始生成器批量产出"的交叉验证

本卡的 1 万文件语料是"1 个 A4 真媒体 × 1 万份拷贝 + 复合目录结构"，**不是** A4 生成器
直接产出的 1 万份异质文件。目录树形状（12,518 目录 / 7 种布局 / CJK 路径）按 `scan_media`
的真实遍历路径构造，但每个文件夹里的文件构成是均匀的。A4 的 `generate.py` 没有批量模式
（`lanes/A/A4.md` §2.6），本卡按任务卡允许的 b) 方案自建语料并在此如实标注。

### 9.5 压测工具不是 oha / wrk

本机没有这些工具，自写压测器有 §1.4 的 6 条限制。最实质的一条是**客户端与服务同机争抢 CPU**。
08 §5 只要求"同一台机器上"做前后对比，所以只要 Rust 版用同一脚本同一参数，这个偏差会被抵消。

---

## 10. 复现方式（给后来的验证者）

```bash
# 0) 环境
cd /Volumes/STU/Code/mediatree-wt/A8
python3.11 -VV                                   # 3.11.15
ffmpeg -version | head -1                        # 9.0.2
cd frontend && NODE_ENV=development npm ci --legacy-peer-deps && npm run build && cd ..

# 1) 语料（全在 /tmp，不提交）
python3.11 tools/golden/perf_corpus.py --out /tmp/a8-corpus/10k --files 10000
python3.11 tools/golden/perf_corpus.py --out /tmp/a8-corpus/scrape-600 --files 600 --kind scrape
# 转码项需要 120 秒源（A4 夹具只有 2 秒）：
ffmpeg -f lavfi -i "testsrc2=size=1280x720:rate=25" -f lavfi -i "sine=frequency=440" \
    -t 120 -c:v libx264 -preset ultrafast -crf 28 -c:a aac -b:a 128k -shortest /tmp/a8-media/long-720p-120s.mp4
python3.11 tools/golden/perf_corpus.py --out /tmp/a8-corpus/transcode --files 20 \
    --video-source /tmp/a8-media/long-720p-120s.mp4

# 2) 七项指标
python3.11 tools/golden/perf_bench.py cold-start --repeat 10 --port 28340
python3.11 tools/golden/perf_rss_bench.py --repeat 5 --idle 300 --port 28810
python3.11 tools/golden/perf_scan_bench.py --mode scan --repeat 5 --port 28620
python3.11 tools/golden/perf_scan_interference.py --repeat 5 --window 20 --port 29012   # 指标 4
python3.11 tools/golden/perf_dvfs_control.py --repeat 3 --window 12 --port 28980        # 指标 4 的对照
python3.11 tools/golden/perf_scrape_bench.py --repeat 5 --port 28652
python3.11 tools/golden/perf_transcode_bench.py --repeat 5 --hold 20 --port 28660
python3.11 tools/golden/perf_firstpaint_bench.py --repeat 5 --port 28730
```

**给 Rust 版的对比约定（不守这几条，数字没有可比性）**

1. 同一台机器（`Mac16,9` / M4 Max / 36 GB / macOS 27.0.1）、同一份 `/tmp/a8-corpus/**`；
2. 同一个压测器 `perf_bench.py` + 同一组参数（`--rps 50 --concurrency 32`）；
3. **指标 4 必须用 `perf_scan_interference.py` 的频率配对方法**（C 组 1 个 `yes`），
   不能直接拿"扫描期 vs 空闲"比较——那会得到被 DVFS 反转的结论（§5.1）；
4. `MEDIA_ROOT` / `DATA_DIR` 语义一致，刮削器显式设为 `none`（否则扫描后自动刮削会污染窗口）；
5. 报 p50 与 p95，每项 ≥5 次采样，取中位数；每轮记录当时的 `load average`；
6. **不预先承诺提速倍数**；任一指标 Rust 更慢，照实写；
7. 转码项的线程数要**分进程归因**（主进程 vs ffmpeg），否则会把 ffmpeg 的 77 线程算到实现头上。

---

## 11. 风险与下一波的调整建议

| 风险 | 影响 | 建议 |
|---|---|---|
| **DVFS 会反转读延迟对比** | 不用配对就会把 +13% 的干扰误读成 −41% 的"改善"（8.63→5.12 ms） | 指标 4 固定用 `perf_scan_interference.py`；写进对比约定 |
| 本机负载 2.3–11.5 波动 | 冷启动与首屏的 p95 被抬高（0.463 s / 1088 ms） | 门槛阶段尽量在 `load < 3` 时跑，或增加采样数取中位数 |
| `uvloop` / `httptools` 未安装 | uvicorn 走 `asyncio` + `h11`，比 `[standard]` 慢；生产镜像装了它们 | 基线数字**偏保守**；若要更贴近生产应装 `uvicorn[standard]` 重测（环境变更，未做） |
| 回放表只有 48 条录制 | 刮削吞吐反映本地管线，不是真实网络 | A7 若要支持更大刮削语料需补录（不在 A8 范围） |
| 783 线程里 770 来自 ffmpeg | 容易被误读成"Python 用了 783 线程" | 所有转码报告都必须分进程归因（§7 给模板） |
| RSS 在 macOS 上有 compressor 回收 | 单次采样可能低到 34.8 MB | 取中位数，并同时报"扫描后 / 空闲后"两个值 |
| 1 万文件语料是均匀拷贝 | 不能替代 A4 的异质文件集 | 若需要更真实分布，先给 A4 生成器加批量模式（A4 卡已记录该缺口） |
| **两次采样被真实网络污染并作废** | 若没发现会得到错误结论 | 所有会触发刮削的项**强制用 `a8_replay_server.py` 启动**（脚本已内置，不靠人记） |
