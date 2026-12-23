# Spec B7 · 播放、探测与字幕

- 规格探索者：B7（WorkBuddy agent）
- 基线 commit：`7975fff6be395f3505728a189ac67b1c86ff1b74`
- 对应实现卡：**E13**（playback）、**E14**（subtitles）、**E12**（media-probe）、E11（artwork 中与播放相关的剧照）
- 金标：`tools/golden/playback_subtitles.py` → `fixtures/golden/playback_subtitles/`（12 个 JSON）
- 卡级证据：`docs/rust-refactor/lanes/B/B7.md`
- 状态：草稿（待评审）

---

## 0. 七个关键问题的结论（先给答案）

### Q1 · Range 解析的精确行为与完整测试矩阵

**Python 行为（`stream.py:122-131`，逐字）：**

```python
def _range_stream(file_path, content_type, file_size, range_header):
    start_str = range_header.replace("bytes=", "").split("-")[0]
    start = int(start_str)                      # ← 1
    end = file_size - 1
    parts = range_header.replace("bytes=", "").split("-")
    if len(parts) > 1 and parts[1]:
        end = int(parts[1])                     # ← 2
    if start >= file_size:
        return Response(status_code=416)        # ← 3
    chunk_size = end - start + 1                # ← 4
```

五个独立缺陷，逐个对应 DIFF-001：

| # | 缺陷 | 触发输入 | Python 实测 | Rust 目标 |
|---|---|---|---|---|
| 1 | 后缀范围没有分支：`'bytes=-500'.replace(...).split('-')[0]` 得 `''`，`int('')` 抛 `ValueError` | `bytes=-500`、`bytes=-0`、`bytes=-1` | **500**（Starlette 错误页 21 字节 `Internal Server Error`） | 206，返回最后 N 字节 |
| 2 | `start > end` 不做检查，`chunk_size` 为负 | `bytes=200-100`（文件 15111 字节） | `Content-Length: -99` → **h11 拒绝发送响应行**，连接直接断开（A6 语料同样记录为 `RemoteProtocolError`） | 416 + `Content-Range: bytes */size` |
| 3 | 终点**从不裁剪**到 `size-1` | `bytes=0-999999999`、`bytes=0-16124` | 206，但 `Content-Length` 声称 1000000000 / 16112，实际只推出 15111 字节 → 客户端等超时或 `IncompleteRead` | 裁剪到 `size-1`，`Content-Length` 与实体一致 |
| 4 | 多段 Range 按单段解析：`'bytes=0-1,5-6'` 的 `parts[1]` 是 `'1,5'`，`int()` 抛异常 | `bytes=0-1,5-6`、`bytes=0-99,200-299` | **500** | 忽略 Range，返回 **200 完整内容** |
| 5 | 只认字面前缀 `"bytes="`：大小写、空格、单位错误全部落到 `int()` 异常 | `BYTES=0-99`、`bytes =0-99`、`items=0-5`、`bytes=abc`、`bytes=`、`bytes=-` | **500** | 同 4：格式错误忽略 Range，返回 **200 完整内容** |

**两处容易被忽略但必须复现/修正的细节：**

- `int()` 是宽容的：`bytes= 0-99`（等号后空格）、`bytes=0 - 99`（连字符两侧空格）、`bytes=+5-10`（前导 `+`）**都能成功**，得到正常 206。Rust 的解析器不能比 `int()` 更严格，否则会产生未登记的差异 → 见矩阵行 `bytes= 0-99` / `bytes=0 - 99` / `bytes=+5-10`。
- `split('-')` 只看前两段：`bytes=5-5-5` 与 `bytes=0-0-0` 都只取 `parts[0]`/`parts[1]`，第三段被丢弃 → 正常 206。Rust 若按 RFC 9110 严格解析成"格式错误"就必须登记差异；**当前 DIFF-001 未覆盖这一条**，见 §6 的 S-07。

**416 分支没有 `Content-Range`**（`stream.py:130` 只传 `status_code=416`），而 DIFF-001 要求带 `bytes */size`。

**Range 测试矩阵**（36 行，全部记录在 `range_matrix.json`；`bytes` 均针对 `fixtures/media/Movies/2019/The.Matrix.1999.1080p.BluRay.x264/…mkv`，15111 字节）：

| 类 | `Range` | Python 状态 | `Content-Range` | `Content-Length` | 实际字节 |
|---|---|---|---|---|---|
| §4.4-1 | `bytes=0-` | 206 | `bytes 0-15110/15111` | 15111 | 15111 |
| §4.4-2 | `bytes=0-0` | 206 | `bytes 0-0/15111` | 1 | 1 |
| §4.4-3 | `bytes=100-199` | 206 | `bytes 100-199/15111` | 100 | 100 |
| §4.4-4 | `bytes=-500` | **500** | — | 21 | 错误页 |
| §4.4-5 | `bytes=-0` | **500** | — | 21 | 错误页 |
| §4.4-6 | `bytes=999999999-` | 416 | — | 0 | 0 |
| §4.4-7 | `bytes=200-100` | **连接断开** | — | — | 0 |
| §4.4-8 | `bytes=0-999999999` | 206 | `bytes 0-999999999/15111` | **1000000000** | 15111 |
| §4.4-9 | `bytes=0-1,5-6` | **500** | — | 21 | 错误页 |
| 边界 | `bytes=15109-15110` | 206 | `bytes 15109-15110/15111` | 2 | 2 |
| 边界 | `bytes=15110-15110` | 206 | `bytes 15110-15110/15111` | 1 | 1 |
| 边界 | `bytes=15110-` | 206 | `bytes 15110-15110/15111` | 1 | 1 |
| 边界 | `bytes=15111-` | 416 | — | 0 | 0 |
| 边界 | `bytes=15211-` | 416 | — | 0 | 0 |
| 边界 | `bytes=0-15110` | 206 | `bytes 0-15110/15111` | 15111 | 15111 |
| 边界 | `bytes=0-15111` | 206 | `bytes 0-15111/15111` | **15112** | 15111 |
| 边界 | `bytes=0-99999` | 206 | `bytes 0-99999/15111` | **100000** | 15111 |
| 边界 | `bytes=100-999999` | 206 | `bytes 100-999999/15111` | **999900** | 15011 |
| 边界 | `bytes=-15111` | **500** | — | 21 | 错误页 |
| 边界 | `bytes=-15112` | **500** | — | 21 | 错误页 |
| 边界 | `bytes=-1` | **500** | — | 21 | 错误页 |
| 边界 | `bytes=-1000` | **500** | — | 21 | 错误页 |
| 格式 | `bytes=` | **500** | — | 21 | 错误页 |
| 格式 | `bytes=-` | **500** | — | 21 | 错误页 |
| 格式 | `bytes=abc` | **500** | — | 21 | 错误页 |
| 格式 | `bytes=0-abc` | **500** | — | 21 | 错误页 |
| 格式 | `items=0-5` | **500** | — | 21 | 错误页 |
| 格式 | `BYTES=0-99` | **500** | — | 21 | 错误页 |
| 格式 | `bytes =0-99` | **500** | — | 21 | 错误页 |
| 宽容 | `bytes= 0-99` | 206 | `bytes 0-99/15111` | 100 | 100 |
| 宽容 | `bytes=0 - 99` | 206 | `bytes 0-99/15111` | 100 | 100 |
| 宽容 | `bytes=+5-10` | 206 | `bytes 5-10/15111` | 6 | 6 |
| 宽容 | `bytes=5-5-5` | 206 | `bytes 5-5/15111` | 1 | 1 |
| 格式 | `bytes=0x10-0x20` | **500** | — | 21 | 错误页 |
| 宽容 | `bytes=0-0-0` | 206 | `bytes 0-0/15111` | 1 | 1 |
| 无 Range | （无） | 200 | — | 15111 | 15111 |

全部 206 行的实体字节已与磁盘切片逐一比对（`bytes_match_disk_slice=true`，16/16），所以"声明的 `Content-Length` 与实际字节不一致"是**响应头层面的**问题，不是字节内容的问题。

**Rust 目标算法**（DIFF-001 已批准，按 RFC 9110 §14.1.2 收窄）：

```
1. 无 Range                  → 200，整文件，Accept-Ranges: bytes，Content-Length = size
2. 语法不合法（含多段、单位错、非数字）→ 忽略 Range，返回 200 完整内容
3. 后缀型 bytes=-N           → N==0 → 416；否则 start = max(0, size-N), end = size-1
4. start > end               → 416 + Content-Range: bytes */size
5. start >= size             → 416 + Content-Range: bytes */size
6. end >= size               → end = size-1（裁剪）
7. 其余                      → 206，Content-Range: bytes S-E/size，Content-Length = E-S+1
```

> **回归门槛**：`range_matrix.json` 的 36 行中，除下表列出的 DIFF-001 行之外，其余行的状态码与 `Content-Range` 必须与 Python 完全一致。DIFF 行：`bytes=-500`、`bytes=-0`、`bytes=-1`、`bytes=-1000`、`bytes=-15111`、`bytes=-15112`、`bytes=200-100`、`bytes=0-999999999`、`bytes=0-15111`、`bytes=0-99999`、`bytes=100-999999`、`bytes=0-1,5-6`，以及 7 个格式错误行（`bytes=`、`bytes=-`、`bytes=abc`、`bytes=0-abc`、`items=0-5`、`BYTES=0-99`、`bytes =0-99`、`bytes=0x10-0x20`）。

---

### Q2 · 转码：ffmpeg 参数、三个响应头、进程组回收

**ffmpeg 参数（`stream.py:160-174`，逐字，audio 与 full 只差 3 个参数）：**

```python
["ffmpeg", "-hide_banner", "-nostdin", "-loglevel", "error",
 "-fflags", "+genpts", "-analyzeduration", "100M", "-probesize", "100M", "-y",
 # 仅当 start > 0：
 "-ss", f"{start:.3f}",
 "-i", "<file_path>",
 "-map", "0:v:0", "-map", "0:a:0?", "-sn",
 # mode == "full"：
 "-c:v", "libx264", "-preset", "ultrafast", "-crf", "23",
 # mode == "audio"：
 "-c:v", "copy",
 "-c:a", "aac", "-b:a", "192k", "-ac", "2",
 "-avoid_negative_ts", "make_zero",
 "-movflags", "frag_keyframe+empty_moov+default_base_moof+faststart",
 "-flush_packets", "1",
 "-f", "mp4", "-"]
```

金标里 11 行 `?transcode=` 用例的 argv 逐项展开在 `transcode.json` 的 `rows[].ffmpeg_argv`（audio 36 项、full 40 项、带 `-ss` 时各 +2 项）。

**三个响应头（`stream.py:228-236`）：**

| 头 | 何时出现 | 精确取值 |
|---|---|---|
| `X-Content-Duration` | 仅当 `_probe_duration()` 为真值（`if total_duration:`）。探测失败或文件缺失时**整个头不出现** | `str(float(format.duration))`，**不做任何舍入**。金标：`"2.023"`、`"2.005"` |
| `X-Transcode-Start` | **总是**出现 | `str(start)`，即 `HttpRequest.query_params` 解析后的 Python float。`start=0` → `"0.0"`；`start=1.5` → `"1.5"`；`start=1.23456789` → `"1.23456789"`（原样，不做 `%.3f`）；`start` 缺失/非数字/负数 → `"0.0"` |
| `X-Transcode-Mode` | **总是**出现 | `"full"` 当且仅当 query 值**逐字**等于 `"full"`；其余一律 `"audio"`（`transcode=lol`、`transcode=AUDIO`、`transcode=audio` 都是 `"audio"`） |

固定头：`Access-Control-Allow-Origin: *`、`Cache-Control: no-store`、`Content-Type: video/mp4`；**没有 `Content-Length`**（chunked）。

`start` 的解析：`max(0.0, float(qs.get("start","0") or 0))`，`ValueError` 时 **静默回退 0.0**（`stream.py:91-94`）。

**进程组 SIGTERM → 2 秒后 SIGKILL（`stream.py:175-226`）：**

1. `Popen(..., start_new_session=True)`（`:181`）—— 独立进程组，`killpg` 能覆盖 ffmpeg 派生的子进程。
2. `_kill_proc()`（`:194-214`）：`os.killpg(pid, SIGTERM)` → `proc.wait(timeout=2)` → 超时则 `os.killpg(pid, SIGKILL)`。每一层都有 `except` 回退到 `proc.terminate()` / `proc.kill()`。
3. 触发点：`iter_transcode()` 的 `finally: _kill_proc()`（`:225-226`）—— 响应生成器被关闭时立即执行，也就是客户端断开的那一刻。
4. **注意**：`_transcode_stream` 本身在 async handler 里被同步调用，`proc.stdout.read(1 MiB)`（`:221`）是**阻塞读**，所以整个转码期间事件循环被占住。这是 DIFF-010 的另一处体现（见 §3.7）。
5. 08 §4.4 要求的"1s / 10s / 60s 断开后 ffmpeg 在 2 秒内消失"属 **E13 的验收**；本卡只固定机制与常量（2 秒），实机回收验证不在本卡范围内。

---

### Q3 · 字幕编码探测顺序与 DIFF-046

**`ENCODING_GUESS`（`subtitles.py:43-56`，完整 12 项，逐项尝试，第一个成功的胜出）：**

```python
["utf-8-sig", "utf-8", "utf-16", "utf-16-le", "utf-16-be",
 "gb18030", "gbk", "big5", "shift_jis", "euc-jp", "cp949", "latin-1"]
```

`_detect_encoding`（`subtitles.py:68-91`）：只读前 **8192** 字节 → 按上表逐项 `raw.decode(enc)` → 第一个不抛 `(UnicodeError, LookupError)` 的返回 → 全部失败才尝试 `charset_normalizer.from_bytes()` → 再失败记 `WARNING` 并返回 `"utf-8"`。

**基线实证（`encoding_detection.json`）：**

| 夹具 / 探针 | 字节数 | 偶数 | 真实编码 | Python 判为 | `get_subtitle_content` |
|---|---|---|---|---|---|
| `Subs/葬送的芙莉莲 S01E01.chs.srt` | 100 | 是 | GBK | **`utf-16`** | **`None`（404）** |
| `葬送的芙莉莲 S01E02.chs.srt` | 155 | 否 | GBK | `gb18030` | 正确 |
| `葬送的芙莉莲 S01E02.cht.srt` | 101 | 否 | Big5 | `gb18030` | **乱码**（`羉砰いゅ Big5 …`） |
| `葬送的芙莉莲 S01E02.utf16.srt` | 90 | 是 | UTF-16（BOM `FF FE`） | `utf-16` | 正确 |
| `葬送的芙莉莲 S01E02.utf8bom.srt` | 58 | 是 | UTF-8 BOM | `utf-8-sig` | 正确 |
| `… - 2160p.chi.ass` / `单视频.chs.ass` | 624 / 626 | 是 | UTF-8 无 BOM | `utf-8-sig` | 正确（BOM 是可选的） |
| 探针 `gbk_even` | 46 | 是 | GBK | **`utf-16`** | **`None`** |
| 探针 `gbk_odd` | 45 | 否 | GBK | `gb18030` | 正确 |
| 探针 `big5` | 45 | 否 | Big5 | `gb18030` | 乱码 |
| 探针 `shift_jis` | 43 | 否 | Shift-JIS | `gb18030` | 乱码 |
| 探针 `euc_jp` | 43 | 否 | EUC-JP | `utf-16-be` | 乱码（`content` 非 None） |
| 探针 `cp949` | 44 | 是 | CP949 | `utf-16` | **`None`** |
| 探针 `latin1` | 37 | 否 | latin-1 | `utf-16` | **`None`** |
| 探针 `utf16le_nobom` / `utf16be_nobom` | 80 | 是 | UTF-16 LE/BE 无 BOM | `utf-8-sig` | 含 `\x00` 的原文 |
| 探针 `gbk_big5_ambiguous` | 12 | 是 | Big5 | `utf-16` | **`None`** |

**两个必须一起理解的现象：**

1. Python 的 `codecs` **utf-16 解码器只要求字节数为偶数，不校验 BOM**，所以任何偶数长度、字节对落在合法码点区的文件都会被 `utf-16` 抢先接受。
2. 但 `Path.read_text(encoding="utf-16")`（`subtitles.py:727`）走的是**增量解码器，它要求 BOM**，于是抛 `UnicodeError` → `get_subtitle_content` 返回 `None` → 路由 404。

也就是说：**偶数长度 GBK 不只是乱码，它直接变成 404**。A6 语料里的 `subtitles.subtitle.undecodable`（`/api/subtitle/5/1000` → 404）就是这条路径。

**Rust 目标（DIFF-046 已批准）：**

```
1. BOM 优先：EF BB BF → utf-8-sig；FF FE → utf-16-le；FE FF → utf-16-be   （唯一可靠信号）
2. 无 BOM 时**排除** utf-16 / utf-16-le / utf-16-be（无 BOM 的 UTF-16 不可靠探测）
3. utf-8 严格解码
4. gb18030（先）/ gbk
5. big5
6. GB18030 与 Big5 的歧义用字符频次或 charset_normalizer 二次判定
7. 仍无法判定 → utf-8 + replacement（与 Python 的最终回退一致，但要打 WARNING）
```

**补充实测（供 E14 写测试）**：`charset_normalizer` 在本机**未安装**（`charset_normalizer_available=false`），所以 Python 的 `subtitles.py:83-89` 回退实际是死路径；而 `latin-1` 永远成功，本来也轮不到它。Rust 不要依赖这个包。

---

### Q4 · 外挂字幕匹配规则

**目录收集（`_collect_external_subtitle_files`，`subtitles.py:389-424`）：**

从视频所在目录 `folder` 出发，被扫描的目录集合是：

```
folder
folder.parent / name           for name in SUBTITLE_DIR_NAMES
folder / name                  for name in SUBTITLE_DIR_NAMES
folder.parent / name / folder.name
folder / name / folder.name
```

`SUBTITLE_DIR_NAMES = ("Subs","subs","Subtitles","subtitles","Subtitle","subtitle","字幕")`（`subtitles.py:24`）。每个被扫描目录还会向下多看**一层子目录**（`:416-421`）。目录去重按 `(st_dev, st_ino)`（`_path_identity`），文件按同一身份去重，最终按 `(parent.name.lower(), name.lower())` 排序。只看 `SUBTITLE_EXTS = {.srt,.ass,.ssa,.vtt,.sub,.idx}`。

**打分阶梯（`_related_file_match_score`，`subtitles.py:513-547`）—— 严格按顺序，命中即返回：**

| 分数 | 条件 |
|---|---|
| 120 | `sub.title 的 stem` == 视频 stem（逐字） |
| 116 | `strip_language_suffix(sub stem)` == 视频 stem |
| **0** | 视频与字幕**都有**集号且不相等 |
| **0** | 视频有集号而字幕没有 |
| **0** | 视频没有集号而字幕有 |
| 100 | `_normalize_name` 后相等 |
| 96 | 归一化后 `strip_lang_suffix(sub) == video` |
| 90 | 归一化后 `sub.startswith(video + " ")` |
| 80 | 归一化后 `sub.startswith(video)` |
| 60 + min(20, 4·n) | token 交集 `n ≥ max(1, min(3, |video_tokens|))` |
| 88 | 集号相同且 `_series_key` 互相包含 |
| 72 | 集号相同，series key 不同 |
| 0 | 其余 |

`_normalize_name`（`:559-563`）：先 `strip_language_suffix`，去掉 `[...]`/`(...)`，lower，`.`/`_`/`-` 换空格，压空白。
`strip_language_suffix` 来自 `anime_naming.py`（B1 已定稿），另有本地词表 `{chi, cn, gb, big5, english, japanese, 简体, 繁体, 中文}`（`_strip_lang_suffix`，`:550-556`）。

**两条兜底：**

- **OpenList 式**（`:297-298`）：当上面的分数 ≤ 0、且集号兼容、且 `_is_openlist_related_subtitle()` 为真时，记 **35** 分。该函数（`:489-506`）对 `.srt/.ass/.ssa/.vtt` 才返回 true，并且要满足以下之一：
  - 单视频目录（`_count_video_files(folder) <= 1`）且字幕就在视频目录里；
  - 单视频目录且字幕在 `SUBTITLE_DIR_NAMES` 目录里，该目录的父目录 ∈ `{video_folder, video_folder.parent}`；
  - 单视频目录且字幕在"二级"字幕目录里（同上再往上一层）；
  - 字幕所在目录名归一化后等于**视频 stem** 或**视频目录名**（这一条**不要求**单视频目录）。
- **唯一候选**（`:302-303`）：若一条都没得分，且整目录**只有一个**字幕候选，则记 **10** 分。

**排序与编号**：`sorted(scored, key=lambda x: (-score, x[1].name.lower()))`（`:307`）。路由把外挂轨编号为 `1000 + i`（`routers/subtitles.py:51`）。

**金标实证（`external_matching.json`）**：夹具里 24 部影片只有 5 部有外挂字幕候选：m5（1 条）、m6（4 条）、m11（1 条）、m21（1 条），其余 0 条。`Subs/` 目录、`Season 1` 双视频目录的行为都被 15 个 synthetic 用例单独钉住，例如：

| synthetic 用例 | 结果 | 说明 |
|---|---|---|
| `exact` / `lang_suffix` / `prefix` / `token_overlap` | 命中 | 120 / 116 / 90 / 60+ |
| `wrong_episode` | **命中**（不是 0！） | 集号不符得 0 分，但"唯一候选"兜底又给了 10 分 |
| `two_videos_no_match` | **两条都命中** | 唯一候选兜底不生效，但 OpenList 的"目录名 == 视频目录名"生效 |
| `single_video_but_binary_ext` | 命中 | `.sub` 不在 `TEXT_SUBTITLE_EXTS`，拿不到 35 分兜底，但仍可由 10 分兜底命中 |
| `only_candidate` | 命中 | 多视频目录 + 唯一候选 → 10 分 |
| `subs_dir_nested_season` / `parent_subs` | 命中 | 证明 `Subs/<folder.name>` 与父目录 `Subs/` 都被扫描 |

> `wrong_episode` 与 `two_videos_no_match` 是"看起来应该没有"却有的用例，Rust **必须逐字复现**，否则 P4 的差异会集中在这些地方。

---

### Q5 · ASS 透传 vs 其他转 VTT

**判定条件（`subtitles.load_external_subtitle`，`subtitles.py:711-718`）：**

| 扩展名 | 处理 | 返回 media type |
|---|---|---|
| `.ass` / `.ssa` | `get_subtitle_content()`（解码后原样返回，**不做任何样式剥离**） | `text/plain` |
| `.vtt` | `get_subtitle_content()` → `_ensure_webvtt()` | `text/vtt` |
| 其余（`.srt` / `.sub` / `.idx` / …） | `convert_external_to_webvtt()` | `text/vtt` |

`SUBTITLE_CONTENT_TYPES`（`:57-62`）：`.ass`/`.ssa` → `text/plain`，`.srt` → `application/x-subrip`，`.vtt` → `text/vtt`。但**路由不使用这张表**：`routers/subtitles.py:86-89` 总是拼 `f"{media_type}; charset=utf-8"`，所以 `.srt` 走的是 `text/vtt`，不是 `application/x-subrip`。

**`.srt` 的转换是纯 Python，不走 ffmpeg**（`subtitles.py:676-680` → `_srt_to_webvtt`，`:751-755`）：只把**行首**的 `HH:MM:SS,mmm` 与 `-->` 之后的 `HH:MM:SS,mmm` 的逗号换成点，然后 `_ensure_webvtt` + `_normalize_ass_styles_in_text`。实测 `"1\n00:00:01,5 --> 00:00:02,25\n…"` → `"WEBVTT\n\n1\n00:00:01.500 --> 00:00:02.250\n…"`（`pure_functions.srt_to_webvtt`）。

**`.sub` 才带 `-sub_charenc`**（`subtitles.py:685-686`）；其他格式直接 `-c:s webvtt -f webvtt -`（`:687-692`）。

**内嵌字幕（`routers/subtitles.py:95,128` → `extract_subtitle_stream_raw`，`subtitles.py:640-661`）：**

- `codec ∈ {ass, ssa}`：`ffmpeg -y -i <file> -map 0:<idx> -c:s copy -f ass|ssa -`，成功且非空 → `(content, "text/plain")`（**原样透传**）。
- 失败或非 ASS/SSA：回落到 `extract_subtitle_stream`（`:621-637`）→ `-c:s webvtt -f webvtt -` + `_post_process_vtt` → `("…", "text/vtt")`。

**实证（`subtitle_conversion.json`）：**

| 输入 | 透传 | media type | 内容 |
|---|---|---|---|
| `… 2160p.chi.ass`（外挂） | 是 | `text/plain` | 612 字节原文，含 `[Script Info]` / `[V4+ Styles]` |
| `单视频.chs.ass`（外挂） | 是 | `text/plain` | 612 字节原文 |
| `… S01E01.chs.srt`（GBK 偶数） | 否 | `text/vtt` | **None → 路由 404** |
| `… S01E02.chs.srt`（GBK 奇数） | 否 | `text/vtt` | 149 字节 `WEBVTT` |
| `… S01E02.cht.srt`（Big5） | 否 | `text/vtt` | 95 字节 `WEBVTT`，正文乱码 |
| `… S01E02.utf16.srt` | 否 | `text/vtt` | 52 字节，正确 |
| `… S01E02.utf8bom.srt` | 否 | `text/vtt` | 55 字节，正确 |
| m4 内嵌 `ass`（jpn） | 是 | `text/plain` | 578 字节 |
| m20 内嵌 `ass`（chi） | 是 | `text/plain` | 582 字节 |
| m21 内嵌 `subrip`（eng） | 否 | `text/vtt` | 67 字节 |

`.ass`/`.ssa` 的**样式剥离只发生在转 VTT 的路径上**（`_normalize_ass_styles_in_text`，`:758-762`，去掉 `{\...}` 与 `<font>`）；透传的 ASS 一个字节都不动。这一点对 F6 的 libass 渲染至关重要。

---

### Q6 · 字体管理

**`resolve_font_path` 的 `system/` 前缀语义（`subtitles.py:179-186`）：**

```python
def resolve_font_path(name: str) -> Path:
    if name.startswith("system/"):
        basename = Path(name).name
        for f in _system_cjk_fonts():
            if f.name == basename:
                return f
        return Path("")          # ← str() == "."，是当前目录，exists() 为 True
    return get_fonts_dir() / Path(name).name    # ← 只取 basename
```

- `system/<basename>`：在 `_system_cjk_fonts()` 里按**文件名精确**查找。找不到时返回 `Path("")`，`str()` 为 `"."`，`Path(".").exists()` 为 **True**，于是 `routers/subtitles.py:240` 的 `if not p.exists()` 不成立，`FileResponse(".")` 抛 `RuntimeError` → **500**（实测 `GET /api/subtitle-fonts/system/NoSuchFont.ttc` → 500）。
- 非 `system/`：`get_fonts_dir() / Path(name).name`。只取 basename，所以 `../escape.ttf` 落在字体目录内（安全），实测 `resolve_font_path("../escape.ttf")` = `<data>/fonts/escape.ttf`。
- **空名**：`resolve_font_path("")` = `get_fonts_dir()` 本身，是个目录，同样 `FileResponse` 抛 `RuntimeError` → **500**（DIFF-048）。

**上传的保存文件名（F-13 / DIFF-016 / DIFF-048 / DIFF-054 交汇点）：**

`routers/subtitles.py:211-226`：

```python
if not file.filename or Path(file.filename).suffix.lower() not in {".ttf",".otf",".ttc",".woff",".woff2"}:
    raise HTTPException(status_code=400, detail="Only font files allowed (.ttf, .otf, .ttc, .woff, .woff2)")
with tempfile.NamedTemporaryFile(suffix=Path(file.filename).suffix, delete=False) as tmp:
    content = await file.read(); tmp.write(content); tmp_path = tmp.name
result = install_font(tmp_path)     # ← install_font 用 Path(file_path).name 作为目标名
```

`install_font`（`subtitles.py:231-238`）按**源路径的 basename** 写文件，所以最终存成 `tmpXXXXXXXX.ttf`。

实测（`font_management.json`）：上传 `MyFancyFont.ttf` → 返回 `{"ok":true,"name":"tmpn5qs0737.ttf","family":"tmpn5qs0737"}`；`DELETE /api/subtitle-fonts/MyFancyFont.ttf` → **404**；只能按 `tmpn5qs0737.ttf` 删。**内容完全不校验**：25 字节的非字体文件也被接收（`content_not_validated`）。

DIFF-016 待批准的提案是"用经过清理的原始文件名 + 校验字体内容"。本规格给出的判定素材：

- 清理必须覆盖：`/`、`\`、`..`、NUL、超长名、非 FONT_EXTS 后缀（后缀已在路由层校验）、保留名（`system/` 前缀的语义冲突）。
- 内容校验建议：`fontTools.ttLib.TTFont` 能打开，且 `sfntVersion` 属于 `\x00\x01\x00\x00` / `OTTO` / `ttcf` / `wOFF` / `wOF2`。
- **冲突处理**：同名文件是覆盖还是加后缀，DIFF-016 未写，需总协调在批准时补一句；本卡按"覆盖（保持 `install_font` 的现状语义）"记录，见 §6 的 S-01。

**`_system_cjk_fonts` 的扫描与缓存（`subtitles.py:142-161`）：**

- `@lru_cache(maxsize=1)`：**进程级**缓存，命中后永不再扫描（`lru_cache_info` 实测 `maxsize=1, currsize=1`）。
- 五个根：`/usr/share/fonts/opentype/noto`、`/usr/share/fonts/truetype/noto`、`/usr/share/fonts/truetype/wqy`、`/System/Library/Fonts`、`/Library/Fonts`。不存在的根直接跳过。
- 每个根 `rglob("*")`，只留 `is_file()` 且后缀 ∈ `FONT_EXTS` 且**文件名**匹配 `CJK_FONT_RE` 的。
- `sorted(result, key=_font_rank)[:32]` —— 先排序再截断。
- `_font_rank`（`:124-139`）：先按 `SYSTEM_FONT_PRIORITY` 的 7 个精确文件名给 0..6；否则含 `notosanscjk`+`regular` → 20；`sourcehansans` → 30；`wqy`/`wenquanyi` → 40；`pingfang`/`hiragino`/`meiryo` → 50；`notoserifcjk` → 60；其他 → 100。同分按文件名排序。
- 本机实测 4 个（`Hiragino Sans GB.ttc`、`Songti.ttc`、`STHeiti Light.ttc`、`STHeiti Medium.ttc`）；Docker 镜像里是 wqy-microhei + 可选 Noto。**金标里的字体名单是机器相关的**（`machine_specific: true`），Rust 测试只能比较**规则**（过滤 + 排名 + 32 上限），不能比较名字。

**`list_fonts` 的响应形状（`subtitles.py:100-121`）：** 先 uploaded（裸文件名、`source="uploaded"`），再 system（`system/` 前缀、`source="system"`）；每项 `{name, size, family, source, default}`，`default` 是 `Path` 相等比较。空字体目录时 `.iterdir()` 不抛错，返回 `[]`。

**`_read_font_family`（`:189-228`）：** `fontTools` 的 nameID 16 → 1；`.ttc` 优先取 family 匹配 `SC|CN|GB|TC|HK|JP|KR` 的 face；`ImportError` 或任何异常回落到 `Path(file_path).stem`。本机**未安装 fontTools**，实测 family 全部等于文件 stem（如 `tmpn5qs0737`）。

---

### Q7 · F-03：async handler 里的全部同步 subprocess

`backend/app` 冻结，所以清单是**对着源码逐行核对过的**（`sync_subprocess.json` 的 `verified_against_source` 用"向上找最近 `def`"的方式确认每一行确实属于所声明的函数，`all_verified: true`）。

| # | 位置 | 函数 | 调用 | timeout | 从哪个 async handler 进入 |
|---|---|---|---|---|---|
| 1 | `stream.py:36` | `_cached_probe` | `subprocess.run(ffprobe -show_format -show_streams)` | 10 s | `api_stream`（`/api/stream`，经 `_probe_duration`）、`api_media_info`（`/api/media-info`） |
| 2 | `stream.py:177` | `_transcode_stream` | `subprocess.Popen(ffmpeg …)` | 无 | `api_stream`（`/api/stream?transcode=`）；**真正的阻塞点是 `:221` 的 `proc.stdout.read(1 MiB)`** |
| 3 | `subtitles.py:252` | `get_subtitle_tracks` | `subprocess.run(ffprobe -show_streams)` | 15 s | `api_subtitle_tracks`（`/api/subtitle-tracks`）、`api_subtitle`、`api_subtitle_content` |
| 4 | `subtitles.py:623` | `extract_subtitle_stream` | `subprocess.run(ffmpeg -c:s webvtt)` | 30 s | `api_subtitle`、`api_subtitle_content`（非 ASS 路径 + ASS 失败回落） |
| 5 | `subtitles.py:644` | `extract_subtitle_stream_raw` | `subprocess.run(ffmpeg -c:s copy)` | 30 s | `api_subtitle`、`api_subtitle_content`（内嵌 ASS/SSA 透传） |
| 6 | `subtitles.py:693` | `convert_external_to_webvtt` | `subprocess.run(ffmpeg -c:s webvtt)` | 30 s | `api_subtitle`、`api_subtitle_content`（外挂非 ass/ssa/vtt） |
| 7 | `covers.py:63` | `generate_continue_snapshot` | `subprocess.run(ffmpeg -frames:v 1)` | 25 s | `api_save_progress`（`/api/progress/{id}`）经 **`BackgroundTasks`** —— 仍在事件循环线程 |
| 8 | `covers.py:192` | `generate_video_still` | `subprocess.run(ffmpeg -frames:v 1)` | 20 s | `api_cover`（`/api/cover`，最后兜底）、`api_episode_still`（`/api/episode-still`） |

**不在清单里的（避免误伤）**：

- `subtitles.find_external_audio_tracks`（`subtitles.py:339-386`）与 `find_external_subtitles`（`:276-336`）—— 只做目录遍历，**不起子进程**。
- `covers.find_local_episode_still`（`:156-173`）—— 只做文件系统探测。
- `updater.py:164,1251,1869,1904` —— 更新路径，归 B9/E16。

**为什么这是 DIFF-010 的依据**：以上 8 个点全部在 `async def` 里**同步**执行（Rust 侧 `stub` 对照见 §3.7）。一次卡住的 `ffprobe`（10–15 s）或 `ffmpeg`（20–30 s）会让**全站所有请求**一起卡住，因为事件循环线程被占住。

**回收契约（E13 的验收依据，本卡只固定机制）：** `start_new_session=True`（`stream.py:181`）→ `killpg(SIGTERM)` → `wait(timeout=2)` → `killpg(SIGKILL)`；触发点是生成器的 `finally`（`:225-226`），即客户端断开时立即执行。08 §4.4 的 1 s / 10 s / 60 s 断开验证归 **E13**，本卡未执行。

---

## 1. 范围

### 1.1 Python 来源（函数级 + file:line）

**`backend/app/stream.py`（238 行，全部）**

| 函数 | 行号 |
|---|---|
| `MIME_MAP` | `:11-19`（20 项） |
| `PROBE_CACHE_TTL` / `_probe_cache_lock` / `_probe_cache` | `:22-24` |
| **`_cached_probe`** | **`:27-49`** |
| `_probe_duration` | `:52-57` |
| **`get_media_info`** | **`:60-76`** |
| **`get_video_stream`** | **`:79-101`** |
| `_full_stream` | `:104-119` |
| **`_range_stream`** | **`:122-155`** |
| **`_transcode_stream`** | **`:158-238`**（含 `_kill_proc` `:194-214`、`iter_transcode` `:216-226`） |

**`backend/app/subtitles.py`（766 行，全部）**

| 函数 | 行号 |
|---|---|
| 常量（`SUBTITLE_EXTS` … `SYSTEM_FONT_PRIORITY`） | `:17-41` |
| **`ENCODING_GUESS`** | **`:43-56`** |
| `SUBTITLE_CONTENT_TYPES` / 两个缓存字典 | `:57-65` |
| **`_detect_encoding`** | **`:68-91`** |
| `get_fonts_dir` / `list_fonts` | `:94-121` |
| `_font_rank` | `:124-139` |
| **`_system_cjk_fonts`** | **`:142-161`** |
| `get_default_subtitle_font_path` | `:164-176` |
| **`resolve_font_path`** | **`:179-186`** |
| `_font_family_from_ttfont` / `_read_font_family` | `:189-228` |
| **`install_font`** / `remove_font` | `:231-247` |
| **`get_subtitle_tracks`** | **`:250-273`** |
| **`find_external_subtitles`** | **`:276-336`** |
| **`find_external_audio_tracks`** | **`:339-386`**（B2 已部分覆盖，本卡只补交叉引用） |
| `_collect_external_subtitle_files` | `:389-424` |
| `_collect_external_audio_files` | `:427-455` |
| `_path_identity` / `_unique_paths` | `:458-475` |
| `_count_video_files` | `:478-482` |
| `_is_subtitle_dir` / `_is_openlist_related_subtitle` | `:485-506` |
| `_subtitle_match_score` / **`_related_file_match_score`** | `:509-547` |
| `_strip_lang_suffix` / `_normalize_name` | `:550-563` |
| `_series_key` / `_extract_episode_number` / `_guess_lang` | `:566-618` |
| **`extract_subtitle_stream`** | **`:621-637`** |
| **`extract_subtitle_stream_raw`** | **`:640-661`** |
| **`convert_external_to_webvtt`** | **`:664-708`** |
| **`load_external_subtitle`** | **`:711-718`** |
| **`get_subtitle_content`** | **`:721-737`** |
| `_post_process_vtt` / `_ensure_webvtt` / `_srt_to_webvtt` / `_normalize_ass_styles_in_text` / `_normalize_ass_styles` | `:740-766` |

**`backend/app/routers/media.py`（176 行，8 个 handler）**

| handler | 行号 |
|---|---|
| `api_stream` | `:50-56` |
| `api_media_info` | `:59-70` |
| `api_cover` | `:73-100` |
| `api_continue_cover` | `:103-112` |
| `api_continue_cover_reset` | `:115-122` |
| `api_cached_cover` | `:125-134` |
| `api_episode_still` | `:137-160` |
| `api_thumbnail` | `:163-176` |
| 辅助 `_safe_local_file` / `_safe_image_roots` | `:23-47` |

**`backend/app/routers/subtitles.py`（242 行，10 个 handler / 12 个装饰器）**

| handler | 行号 |
|---|---|
| `api_subtitle_tracks` | `:26-71` |
| `api_subtitle` | `:74-104` |
| `api_subtitle_content` | `:107-134` |
| `api_subtitle_file` | `:137-152` |
| `api_external_play_playlist` | `:155-184` |
| `api_list_fonts` | `:187-189` |
| `_font_media_type` | `:192-199` |
| `api_default_subtitle_font`（GET+HEAD） | `:202-208` |
| `api_upload_font` | `:211-226` |
| `api_delete_font` | `:229-233` |
| `api_serve_font`（GET+HEAD） | `:236-242` |

**`backend/app/covers.py`（与播放相关部分）**

| 函数 | 行号 |
|---|---|
| `should_use_continue_snapshot` | `:11-18` |
| `_video_cache_identity` / `continue_snapshot_path` | `:21-32` |
| `get_continue_snapshot` / `delete_continue_snapshot` | `:35-48` |
| **`generate_continue_snapshot`** | **`:51-81`** |
| `find_local_episode_still` | `:156-173` |
| **`generate_video_still`** | **`:176-209`** |

**`backend/app/main.py`**：`api_media_file:911`、`api_save_progress:328`（续播截图的 `BackgroundTasks` 在 `:340-342`）。

### 1.2 前端调用方

| 方法 | 位置 | 用途 |
|---|---|---|
| `api.streamUrl(id, …)` | `frontend/src/api/endpoints.ts` | `/api/stream/{id}?transcode=&start=` |
| `api.mediaInfo(id)` | 同上 | `/api/media-info/{id}` |
| `api.subtitleTracks(id)` | 同上 | `/api/subtitle-tracks/{id}` |
| `api.subtitleUrl(id, idx)` | 同上（只拼 URL） | `/api/subtitle/{id}/{idx}`，浏览器直接 GET |
| `api.subtitleContent(id, idx)` | 同上 | `/api/subtitle-content/{id}/{idx}`，带 Bearer |
| `api.externalPlaylistUrl(id)` | 同上 | `/api/external-play/{id}.m3u` |
| `api.fontUrl(name)` / `api.defaultSubtitleFontUrl()` | 同上（只拼 URL） | `/api/subtitle-fonts/*` |
| `api.listFonts()` / upload / delete | 同上 | `/api/subtitle-fonts*` |
| `resolveMediaUrl` / `media token` | `frontend/src/api/mediaUrls.ts` | 给 `<video>`、字幕、封面附加 `?token=` |
| AC3 自动转码判定 | `frontend/src/components/VideoPlayer.tsx`、`src/player/*` | 用 `mediaInfo` 的 `audio_codec` 决定是否 `?transcode=audio` |
| ASS 渲染 | `frontend/src/components/artplayerPluginAss.ts` | 依赖 `text/plain` 的 ASS 透传 + `/fonts/SourceHanSansCN-Bold.woff2` |

### 1.3 不在本规格范围内

- 封面/剧照的**下载与压缩**、封面缓存键 → **B2 / E11**（本卡只定 `generate_video_still` 与 `generate_continue_snapshot` 的 ffmpeg 调用与缓存文件名）。
- `find_external_audio_tracks` 的完整语义 → **B2 §3.6**（本卡只补它在 `/api/media-info` 里的调用位置）。
- 鉴权、媒体 token、库密码 → **B8**（DIFF-004 / DIFF-011）。
- 网关的超时、Range 透传、断连传播 → **C5**（本卡只定模块侧的 Range 语义）。
- 前端播放器的 AC3 判定细节 → **F6**。

---

## 2. 对外接口

鉴权级别与 `timeout_ms` 一律以 `contracts/routes.yaml` 为准（本卡只做交叉核对，`route_contract.json` 列了 21 行）。

### 2.1 `GET /api/stream/{movie_id}`（`playback.stream`）

- 鉴权 `media`，`timeout_ms: 0`（不限），`stream: true`
- Query：`transcode`（str，默认 `""`）、`start`（float，默认 `0`）、`token`（隐式）
- 404：movie 不存在（`routers/media.py:54-55`）→ `{"detail":"Not Found"}`
- 404：文件不存在（`stream.py:81-82`）→ 正文 `File not found`（14 字节），**没有 `Content-Type` 头**（`Response(..., content="...")` 是 `Response` 而非 `PlainTextResponse`），**不是** JSON 信封
- 200 / 206 / 416 / 500 / 连接断开：见 §3.1
- 副作用：可能启动一个 `ffmpeg` 子进程

### 2.2 `GET /api/media-info/{movie_id}`（`media_probe.media_info`）

- 鉴权 `media`，`timeout_ms: 120000`，`stream: false`
- 200：`{duration: float, video_codec: str, audio_codec: str, audio_channels: int, container: str, external_audio_tracks: [ExternalAudioTrack]}`
- 404：movie 不存在。**文件缺失不给 404**，给全零字段 + `container`（`stream.py:62-64`）
- 金标：m20 → `{"duration":2.023,"video_codec":"h264","audio_codec":"aac","audio_channels":2,"container":"mkv","external_audio_tracks":[]}`

### 2.3 `GET /api/subtitle-tracks/{movie_id}`（`subtitles.tracks`）

- 鉴权 `media`，`timeout_ms: 120000`，`stream: false`
- 200：`[SubtitleTrack]`，内嵌在前（保留 ffprobe 的 `index`），外挂从 `1000` 起
- 内嵌项键集：`{index, stream_index, codec, language, title, format, url, source, is_external, web_supported}`
- 外挂项键集：上面 + `name`（且 `title`/`name` 都是文件名，`stream_index: -1`）
- `web_supported` 内嵌：`codec.lower() in {ass,ssa,srt,subrip,webvtt,vtt,mov_text}`；外挂：`suffix in TEXT_SUBTITLE_EXTS`
- 404：movie 不存在
- **注意**：`language` 内嵌取 `tags.language`，缺省 `"und"`；`title` 取 `tags.title`，缺省等于 `tags.language`，再缺省 `""`

### 2.4 `GET /api/subtitle/{movie_id}/{track_index}`（`subtitles.subtitle`）

- 鉴权 `media`，`stream: true`
- `track_index >= 1000` → 外挂第 `track_index-1000` 条；否则按内嵌 `index` 精确匹配
- 200：`media_type + "; charset=utf-8"`，附 `Access-Control-Allow-Origin: *`
- 404：movie 不存在 / 索引越界 / 内容为 None（含 DIFF-046 的偶数 GBK）

### 2.5 `GET /api/subtitle-content/{movie_id}/{track_index}`（`subtitles.subtitle_content`）

与 2.4 同 payload，但**不带任何 CORS 头**（`routers/subtitles.py:119-122`）。这是**必须逐字复现**的不对称。

### 2.6 `GET /api/subtitle-file/{movie_id}/{track_index}/{filename}`（`subtitles.subtitle_file`）

- `track_index < 1000` → 404（外挂通道）
- 200：`FileResponse(path, filename=p.name)` → `Content-Disposition: attachment; filename*=utf-8''…`；`content-type` 取自扩展名的 mimetypes 猜测（`.ass` 实测 `audio/aac`，因为 mimetypes 把它当成 AACS 音频！**必须逐字复现**）
- `filename` 参数**只影响下载名**，不参与路径

### 2.7 `GET /api/external-play/{movie_id}.m3u`（`playback.external_playlist`）

- 鉴权 `media`；`path_mapping` 见 ADR-013 / `routes.yaml` 的 notes（axum 不能给参数段加字面后缀）
- 200：`audio/x-mpegurl`，`Content-Disposition: attachment; filename="mediatree-{id}.m3u"`
- 内容：`#EXTM3U`，每条外挂字幕两行 `#EXTVLCOPT:sub-file=` / `#EXT-X-MPV-OPT:sub-file=`，然后 `#EXTINF:-1,{title|code|文件名}`，最后 `stream_url`
- 基址：`request.base_url`，但 host 为 `0.0.0.0` / `::` / `[::]` 时改写为 `http://127.0.0.1[:port]`
- `token` query 会以 `?token=<quote(token)>` 附加到所有 URL
- 非整数 id → **422**（FastAPI 路径校验）

### 2.8 字体 5 条

| 路由 | 鉴权 | 响应 |
|---|---|---|
| `GET /api/subtitle-fonts`（`subtitles.fonts.list`） | public | `{"fonts":[{name,size,family,source,default}]}` |
| `GET`/`HEAD /api/subtitle-fonts/default` | public | 字体字节；`Cache-Control: public, max-age=86400`；无默认字体 → 404 |
| `POST /api/subtitle-fonts/upload` | app | `{"ok":true,"name":…,"family":…}`；后缀不合法 → 400（中文之外的英文 detail 逐字保留） |
| `DELETE /api/subtitle-fonts/{name}` | app | `{"ok":true}` / 404 |
| `GET`/`HEAD /api/subtitle-fonts/{name:path}` | public | 字体字节 / 404；空名与未知 `system/*` → **500**（DIFF-048） |

---

## 3. 内部逻辑

### 3.1 Range 解析（`stream.py:79-155`）

| 条件 | 结果 | 证据 |
|---|---|---|
| 文件不存在 | `Response(404, "File not found")`，纯文本 | `:81-82` |
| `?transcode=` 非空 | 转码分支，**Range 头被完全忽略** | `:90-96` |
| 无 `Range` 头 | `_full_stream` → 200 + `Content-Length: size`，`Accept-Ranges: bytes`，`Access-Control-Allow-Origin: *` | `:98-99,104-119` |
| 有 `Range` | `_range_stream` | `:101,122-155` |
| `int(start_str)` 抛异常 | **未捕获 → 500** | `:124` |
| `int(parts[1])` 抛异常 | **未捕获 → 500** | `:128` |
| `start >= size` | `Response(416)`，空体，**无 Content-Range** | `:129-130` |
| `chunk_size <= 0` | 206 + 负 `Content-Length` → h11 拒绝 → 连接断开 | `:131,148` |
| `end >= size` | **不裁剪**，`Content-Range` 与 `Content-Length` 都按请求值 | `:125,147-148` |
| 其余 | 206 + `Content-Range` + 三个 CORS 头 | `:144-155` |

**206 独有的三个头**（200 分支没有）：`Access-Control-Allow-Headers: Range, Content-Type`、`Access-Control-Expose-Headers: Content-Range, Accept-Ranges, Content-Length`、`Content-Range`。200 分支只有 `Access-Control-Allow-Origin`。

**413 的读块大小**：`_full_stream` 与 `_range_stream` 都是 `8192*1024` = 8 MiB（`:108,138`）。

### 3.2 转码（`stream.py:158-238`）

见 Q2。补充：

- `_transcode_stream` **不检查文件是否存在**（已在 `get_video_stream:81` 检查过）。
- `mode` 的归一化在 `get_video_stream:95` 完成：`"full" if transcode_mode == "full" else "audio"`。`_transcode_stream` 自己也有一份同样的分支（`:164`），两处一致。
- `_probe_duration` 失败 → `0.0` → 不设 `X-Content-Duration`。
- 转码响应**没有 `Accept-Ranges`**，也**不处理 `Range`**。

### 3.3 编码探测（`subtitles.py:68-91`）

见 Q3。补充边界：

| 条件 | 结果 | 证据 |
|---|---|---|
| 打开失败（`OSError`） | 返回 `"utf-8"`，不记日志 | `:72-76` |
| 命中任意一项 | 立即返回该项，**不读完整个文件** | `:77-81` |
| 全部失败 | `charset_normalizer.from_bytes(raw).best()` | `:83-89` |
| 仍失败 | `WARNING` + `"utf-8"` | `:90-91` |
| 文件 > 8192 字节 | **只用前 8192 字节判定**，但解码读全文 | `:74` vs `:727` |

`LookupError` 也被捕获（编码名不存在时），所以扩充表不会因名字拼错而崩。

### 3.4 外挂字幕匹配（`subtitles.py:276-336`）

见 Q4。补充：

- 缓存：`_external_sub_cache`，键是**视频路径字符串**，5 s TTL，最多 256 项，淘汰最老时间戳（`:277-281,331-335`）。命中时返回 `[dict(item) for item in cached]` **深拷贝一层**。
- 早退：`folder` 不存在 → `return []`（`:286-287`），**不写缓存**。
- 日志：每次匹配与每次汇总都 `logger.info`（`:324-330`），含文件名 → 日志里会出现真实路径。

### 3.5 ASS 透传 vs 转 VTT

见 Q5。

### 3.6 字体管理

见 Q6。补充两个细节：

- `list_fonts` 的顺序 = `fonts_dir.iterdir()` 的**文件系统顺序**（uploaded）再拼 system 列表，**没有排序**。金标记录的是本机顺序；Rust 若排序必须登记。
- `get_default_subtitle_font_path`（`:164-176`）：uploaded 里文件名或 family 匹配 `CJK_FONT_RE` 的按 `_font_rank` 排序取第一个；没有则取 ``_system_cjk_fonts()[0]``。**它自己也有一个 5 秒都没有的缓存** —— 每次都重新 `iterdir()` 并读每个字体的 family（fontTools 可用时是真实解析，很慢）。

### 3.7 同步子进程（F-03）

见 Q7。

---

## 4. 数据读写

### 4.1 读取

- `movies`：`get_movie_detail(movie_id)`（`database.py`）—— 本规格的所有 handler 都先查这一行，取 `path` / `external_audio_tracks` / `cover_local` / `episode_still_local` / `episode_still` / `tmdb_type` / `tmdb_episode` / `episode_number` / `content_role` / `javdb_thumbnails`。
- 文件系统：媒体目录（外挂字幕扫描）、`data/fonts`、`data/covers`、`data/stills`、系统字体根。
- **没有 SQL 直接写在 B7 的文件里**（本卡范围内零 SQL），所以**不需要 storaged 命令**。

### 4.2 写入

B7 范围内**只有文件系统写入**：

| 位置 | 写什么 | 证据 |
|---|---|---|
| `install_font` | `data/fonts/<source basename>` | `subtitles.py:231-238` |
| `remove_font` | 删除 `data/fonts/<basename>` | `:241-247` |
| `generate_continue_snapshot` | `data/stills/continue/<md5>.jpg`（先写 `.tmp.jpg` 再 `replace`） | `covers.py:55-74` |
| `generate_video_still` | `data/stills/<md5>.jpg`（**直接写，无临时文件**） | `covers.py:188-202` |

`generate_video_still` 与 `generate_continue_snapshot` 的原子性不同（后者有 tmp+replace），Rust 可以统一为原子写，但**缓存文件名必须逐字节一致**：

- 续播截图：`md5("continue:" + str(path.resolve()) + ":" + st_mtime_ns + ":" + st_size)[:16]`
- 视频剧照：`md5(cache_key or f"{path}:{st_mtime_ns}:{st_size}")[:16]`
- `/api/cover` 兜底：`cache_key = f"cover:{movie['path']}"`（`routers/media.py:97`）

### 4.3 storaged 命令草案

**无。** B7 的 handler 只读 `movies` 一行（由 catalog 模块提供查询），不写数据库。

---

## 5. 边界与异常

| 场景 | 行为 | 证据 |
|---|---|---|
| 媒体文件被删除但行还在 | `/api/stream` → 404 纯文本；`/api/media-info` → 200 全零字段 | `stream.py:81,62` |
| 挂载点消失 | 外挂字幕扫描 → 空列表；`folder.exists()` 为假时直接 `return []` | `subtitles.py:286-287` |
| 权限不足读字幕 | `OSError` → `_detect_encoding` 返回 `"utf-8"`；`read_text` 抛错 → 返回 `None` → 404 | `:75-76,735-737` |
| 字体目录不可写 | `install_font` 抛 `OSError` → **500**（未捕获） | `:235-237` |
| ffprobe 超时 | `subprocess.TimeoutExpired` → `_cached_probe` 吞掉返回 `{}` → duration 0 | `stream.py:42-43` |
| ffmpeg 字幕转换失败 | `returncode != 0` → `WARNING` + `None` → 404 | `subtitles.py:702-708` |
| 内嵌 ASS 提取失败 | 回落到 webvtt 转换；再失败 → `None` → 404 | `:654-661` |
| ffmpeg 转码启动失败 | `killpg(SIGKILL)` 那个（还没 set 的）pid，然后重新抛 → 500 | `stream.py:183-192` |
| 客户端在转码中断开 | 生成器 `finally` → SIGTERM → 2 s → SIGKILL | `:225-226,194-214` |
| `track_index` 为负 | `>= 1000` 为假 → 内嵌匹配不到 → 404 | `routers/subtitles.py:80,93` |
| `movie_id` 为负 / 0 | 查不到 → 404 | 各 handler |
| 字体名含 `/`（DELETE） | Python 在该 URL 上是 **405**（路由形状不匹配），不是 404 | DIFF-054 |
| 字体名含 `/`（GET） | 走 `{name:path}`，`resolve_font_path` 只取 basename | `:186` |

---

## 6. 可疑行为

| # | 现象 | 证据 | 建议 | DIFF |
|---|---|---|---|---|
| S-01 | 字体上传保存临时文件名；内容完全不校验 | `routers/subtitles.py:211-226` → `subtitles.py:231-238` | 用清理后的原始文件名 + 校验 sfnt 头；**同名冲突策略需总协调补一句** | **DIFF-016（待批准）** |
| S-02 | 后缀范围 `bytes=-N` → 500 | `stream.py:124` | 按 RFC 实现后缀范围 | **DIFF-001（已批准）** |
| S-03 | 反向范围 → 负 `Content-Length` → 连接断开 | `stream.py:131,148` | 416 + `Content-Range: bytes */size` | **DIFF-001** |
| S-04 | 终点不裁剪 → `Content-Length` 与实际字节不符 | `stream.py:125,147-148` | 裁剪到 `size-1` | **DIFF-001** |
| S-05 | 多段 Range 与格式错误 → 500 | `stream.py:123-128` | 忽略 Range，返回 200 | **DIFF-001** |
| S-06 | 416 不返回 `Content-Range` | `stream.py:130` | 补 `bytes */size` | **DIFF-001** |
| S-07 | `bytes=5-5-5` / `bytes=0-0-0`（三段）被 `split('-')` 截断后**成功**返回 206 | `stream.py:126-128` | Rust 若按 RFC 判为格式错误（→200）就产生未登记差异。**建议总协调在 DIFF-001 里补一句**："多余分段视为格式错误"或"与 Python 一致只取前两段" | 需 **DIFF-001 补充说明** |
| S-08 | `bytes= 0-99` / `bytes=0 - 99` / `bytes=+5-10` 被 `int()` 宽容接受 | 同上 | Rust 解析器不能比 `int()` 严；建议明确"按 `int()` 的宽容度解析" | 需 **DIFF-001 补充说明** |
| S-09 | 偶数长度 GBK / 全部 Big5 被判为 `utf-16`，且 `read_text` 要求 BOM → **404**（不只是乱码） | `subtitles.py:43-56,727` | BOM 优先、无 BOM 排除 utf-16、gb18030 再 big5 | **DIFF-046（已批准）** |
| S-10 | Shift-JIS / EUC-JP / CP949 永远走不到（gb18030 先接受） | `subtitles.py:49-57` | 保持现状（这些是字幕里极罕见的编码），或按 DIFF-046 的顺序顺带修好 | 无（DIFF-046 未覆盖，见下） |
| S-11 | `latin-1` 永远成功 → `charset_normalizer` 回退是死代码 | `subtitles.py:55,83-89` | Rust 不做这段回退，或明确保留为最后兜底 | 无（实现约束） |
| S-12 | `GET /api/subtitle-fonts/`（空名）→ 500；未知 `system/*` → 500 | `subtitles.py:185` → `routers/subtitles.py:240` | 均返回 404 | **DIFF-048（已批准）** |
| S-13 | `DELETE /api/subtitle-fonts/` → 405（`Allow: GET`） | Starlette 路由形状 | 返回 404 | **DIFF-054（已批准）** |
| S-14 | `/api/subtitle` 带 CORS 头，`/api/subtitle-content` 不带 | `routers/subtitles.py:86-89` vs `:119-122` | **保持现状**（前端已知这个差异） | 无 |
| S-15 | `/api/subtitle-file` 用 mimetypes 猜类型，`.ass` → `audio/aac` | 实测 | **保持现状**（逐字复现） | 无 |
| S-16 | `/api/subtitle-tracks` 内嵌 `title` 缺省等于 `tags.language`，再缺省 `""`；外挂 `title` 是完整文件名 | `subtitles.py:268` vs `routers/subtitles.py:63` | 保持现状 | 无 |
| S-17 | 外挂轨 `index` 是 `1000 + 列表下标`，列表变化时索引漂移 | `routers/subtitles.py:51` | 保持现状（稳定排序即可复现） | 无 |
| S-18 | `wrong_episode` 与 `two_videos_no_match` 里的"意外命中"（10 分 / OpenList 35 分兜底） | `subtitles.py:297-303,503-506` | **必须逐字复现**，不得"修好" | 无 |
| S-19 | `generate_video_still` 直接写目标文件（无临时文件），并发两路会写出半个 JPEG | `covers.py:192-206` | Rust 用 tmp+rename（响应不变，属实现改进） | 无（BD 层） |
| S-20 | `get_default_subtitle_font_path` 每次调用都重新读所有字体的 family（fontTools 可用时） | `subtitles.py:164-176` | Rust 在启动时扫一次 | 无（01-findings §4 已列入） |

---

## 7. 金标说明

### 7.1 输入集合

- `fixtures/media/`（A4 夹具，mtime 由 `fixtures/media/MANIFEST.json` 复原并断言）
- `fixtures/db/user-state.db`（只读，用于取 `movies` 行的 id / path）
- 16 个合成编码探针 + 15 个合成匹配目录（运行时在临时目录生成，不进仓库）

选取理由：

| 覆盖点 | 夹具 |
|---|---|
| 内嵌 ASS（中/日） | m4、m20 |
| 内嵌 SRT | m21 |
| 外挂 GBK 偶数（100 B） | m5 / `Subs/…S01E01.chs.srt` |
| 外挂 GBK 奇数（155 B） | m6 / `…S01E02.chs.srt` |
| 外挂 Big5（101 B） | m6 / `…S01E02.cht.srt` |
| 外挂 UTF-16 BOM（90 B） | m6 / `…S01E02.utf16.srt` |
| 外挂 UTF-8 BOM（58 B） | m6 / `…S01E02.utf8bom.srt` |
| 外挂 UTF-8 ASS | m21、m11 |
| 单视频目录 | m11、m20、m21 … |
| 双视频目录 | m6、m12、m13、m23、m24 |

### 7.2 输出格式（12 个 JSON）

| 文件 | 内容 |
|---|---|
| `constants.json` | `ENCODING_GUESS`、`MIME_MAP`、各类扩展名集合、`SYSTEM_FONT_PRIORITY`、`CJK_FONT_RE` |
| `route_contract.json` | 21 条 B7 路由的 owner / auth / stream / diffs（与 `routes.yaml` 交叉核对） |
| `sync_subprocess.json` | 8 个同步子进程点 + 源码逐行核对结果 + 回收契约 |
| `probe.json` | 24 部影片的 ffprobe 摘要、`media_info`、缓存规则 |
| `range_matrix.json` | 36 行 Range：状态 / 头 / 实际字节 / sha256 / 与磁盘切片比对 / oracle 自校验 |
| `transcode.json` | 11 行 `?transcode=` 的解析结果、响应头、完整 ffmpeg argv |
| `encoding_detection.json` | 7 个夹具 + 16 个探针的探测结果与解码结果 |
| `subtitle_conversion.json` | 外挂 7 + 内嵌 3 的透传/转换判定 + 5 个纯函数样例 |
| `external_matching.json` | 24 部影片的候选与命中 + 15 个合成匹配用例 |
| `font_management.json` | 系统字体扫描、`resolve_font_path` 6 个探针、上传/删除、`list_fonts` |
| `route_matrix.json` | 37 行 handler 级响应（9 个路由族） |
| `MANIFEST.json` | 输入 sha256、基线 commit、生成命令、各文件 sha256、aggregate |

`range_matrix.json` 的每行都带 `oracle`（按 `_range_stream` 的算术独立重写一遍）与 `python`（真实调用），两者不一致时写 `oracle_mismatch`。**当前 0 处不一致**，证明 oracle 与代码同步。

### 7.3 生成命令

```bash
python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --restore-mtimes
PYTHONPATH=backend TZ=UTC MT_NET_OFFLINE=1 \
  python3.11 -I tools/golden/playback_subtitles.py \
  --out fixtures/golden/playback_subtitles/
```

前置断言（脚本内）：`TZ == "UTC"`、`MT_NET_OFFLINE == "1"`、`fixtures/media/MANIFEST.json` 的 sha256 == `d78b5e54…4532`、mtime 复原后逐文件校验。

### 7.4 两次生成的 sha256

| 文件 | sha256 |
|---|---|
| `constants.json` | `0ea51cbf93ea42786d2b4fd54cff36b4fa974619397ed020475d6e0f1116ed4a` |
| `encoding_detection.json` | `1661e3f8498ce1bc41c9547038bcdb3c4f3086cc49a487c88f1d0f4addead6ba` |
| `external_matching.json` | `57bc2f700266c15c6da700db7792324da0d59647c0bed18940bcc9db10c40086` |
| `font_management.json` | `53c05da8366c5269b2a338eb6bca5e88332a9a5fd77eade7d12ce8fd96b4425a` |
| `probe.json` | `60cf29226b697348a5cfaddd66f21a4039c331a68a6f057828f25fefba0dd92b` |
| `range_matrix.json` | `e1220e46e41da9de87e29a0693ac4ec09fdbbd46eb2585227de7a6a60fbc1258` |
| `route_contract.json` | `05f0e794c1eb11f5e6c2a2e8021fdfcd8860c0802a40f0b3a6b1ae04a40bcc37` |
| `route_matrix.json` | `b554141008251429539156f7383215e929c016ff4fadb5e27be5fa8793992ffb` |
| `subtitle_conversion.json` | `f87de86283649cd6ff13b0932004fbb9a3beaef762bb7a44e87a1059bc396a5e` |
| `sync_subprocess.json` | `75b46cb08a6449504e96395273fe9929e8e6bc0f4691ff24cfaae8255c4f23c3` |
| `transcode.json` | `694cef159baf4a871e097ed39ac99b12142571d97ba93b2af2a861fe915ad4c1` |
| `MANIFEST.json` | `3f64e01b319bc33dd0543e64b55cfa7370b69dbabf6b5a62db55ba446ff42973` |
| **aggregate** | **`a3068ff426228364c96ff837faec37e5ebb1e2a2f23c20c42d82c013dd5e56ec`** |

两次独立运行（`/tmp/b7gold1` 与 `/tmp/b7gold2`）`diff -r` 无差异；第三次运行输出到 `/tmp/b7verify` 后与仓库内文件 `diff -r` 同样无差异。

### 7.5 金标如何被消费

| 卡 | 消费方式 |
|---|---|
| **E13** | `range_matrix.json` 全 36 行（DIFF-001 行按 Rust 行为判定，其余逐字节一致）；`transcode.json` 的 argv 与三个响应头；断连回收按 §3.7 的机制，1 s / 10 s / 60 s 实测 |
| **E12** | `probe.json` 的 `media_info` 与 `streams`；缓存键/TTL/容量；`DIFF-010` 的异步化 |
| **E14** | `encoding_detection.json`（DIFF-046 后按 Rust 行为判定）、`subtitle_conversion.json`、`external_matching.json`、`font_management.json`、`route_matrix.json` |
| **E11** | `probe.json` 里与剧照相关部分（缓存键）；`font_management.json` 的字体名规则 |
| **A10 harness** | `range_matrix.json` 的 `python` 列可作预期值；`route_matrix.json` 的状态码与 `content-type` 可作对照（注意 font 行是机器相关的） |
