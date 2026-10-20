# fixture-gen · A4 夹具媒体生成器

用 ffmpeg **离线**生成 Rust 重构测试所需的夹具媒体，产出 `fixtures/media/` 与
`fixtures/media/MANIFEST.json`。任务卡见
[`docs/rust-refactor/07-workstreams.md`](../../../docs/rust-refactor/07-workstreams.md) 的 A4 行，
执行记录与验证证据见 [`docs/rust-refactor/lanes/A/A4.md`](../../../docs/rust-refactor/lanes/A/A4.md)。

## 为什么要有这个工具

`06-collaboration.md` 红线 12 禁止提交大文件，`08-verification.md` 第 3 节又要求金标
「不依赖本机时区，也不依赖文件 mtime（夹具生成时固定 mtime）」。所以夹具媒体既要能
**重建**，又要**逐字节可复现**。这个工具保证：

| 要求 | 做法 |
|---|---|
| 逐字节可复现 | 所有 FFmpeg 调用带 `-fflags +bitexact -flags +bitexact`（输入侧与输出侧各一次）、`-map_metadata -1`、`-threads 1`，并以 `TZ=UTC` / `LC_ALL=C` 运行 |
| mtime 固定 | 生成后把所有文件与目录的 mtime 显式设为 `2020-01-01T00:00:00Z`（`1577836800`）。`scanner.scan_media` 用**目录** mtime 推导 `created_at`，所以目录也要固定，且必须在文件之后设置 |
| 完全离线 | ffmpeg 一律带 `-protocol_whitelist file,pipe`；输入只来自 lavfi 合成源与仓库内文本文件 |
| 单文件 < 1 MiB | 2 秒时长 + 极低码率，实测每个媒体文件 10–20 KiB，最大文件约 17 KiB |

## 用法

```bash
# 生成（干净环境：输出目录为空）
python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media

# 输出目录已有产物时先清空
python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --force

# 校验：sha256 / size / mtime / 大小上限 / 覆盖表 / 离线参数
python3.11 rust/tools/fixture-gen/verify.py --manifest fixtures/media/MANIFEST.json

# 验收：在两个全新临时目录各生成一次，比对清单与全部文件的 sha256
bash rust/tools/fixture-gen/check-reproducible.sh
```

依赖：`ffmpeg` / `ffprobe`（需 `libx264`、`libx265`、`aac`、`ac3`、`eac3` 编码器）与
`python3.11`。生成过程不访问网络。

## 文件

| 文件 | 作用 |
|---|---|
| `generate.py` | 主生成器：建目录 → 生成视频（含内嵌字幕）→ 元数据/图片 → 外挂字幕 → 固定 mtime → 写 `MANIFEST.json` |
| `samples.json` | **文件名 / 目录名 / 字幕文本清单**（可替换的独立数据文件，B1/B2 定稿后回填） |
| `presets.json` | **编码组合预设**（h264+aac / h264+ac3 / hevc+eac3），新增组合不用改代码 |
| `verify.py` | 独立校验器，不依赖生成器内部状态 |
| `check-reproducible.sh` | 干净环境两次生成 + 比对 |

## 覆盖范围

编码组合、字幕、元数据、目录结构与命名形态的逐项对照，以及 `samples.json` 里每条样本
对应的 Python 行为证据，见 [`docs/rust-refactor/lanes/A/A4.md`](../../../docs/rust-refactor/lanes/A/A4.md)。

## 回填约定

`samples.json` 的 `_meta.status` 已标注「待 B1/B2 定稿后回填」。B1（命名）与 B2（扫描）
的规格落地后：

1. 只改 `samples.json` 的 `videos` / `dirs` / `subtitle*` 数组，**不改** `generate.py`；
2. 跑一次 `check-reproducible.sh`，把新的两次 sha256 贴回 `A4.md`；
3. 若新增编码组合，加到 `presets.json` 的 `presets` 里，并在 `generate.py` 的
   `REQUIRED_COVERAGE` 中补上对应键。

## 注意

- 生成器只在输出目录**空目录**前提下工作；`--force` 会删除输出目录下除
  `MANIFEST.json` 之外的所有内容，别把 `--out` 指向仓库其他位置。
- `fixtures/media/` 下除了 `MANIFEST.json` 之外都由本工具生成，不手工编辑。
