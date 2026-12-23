#!/usr/bin/env python3.11
"""A8 · 性能基线语料生成器（批量模式，A4 生成器没有实现的那部分）

A4（`rust/tools/fixture-gen/`）交付的是"各类测试文件各一份"的小夹具（47 文件 / 36 目录），
它的 `README.md` 与 `lanes/A/A4.md` 都明确写了**没有实现批量模式**。A8 的性能基线需要
"1 万个文件"的规模，因此本脚本补上这一块，并且刻意**不重新发明媒体文件**：

- 媒体文件用 `--video-source` 指向 A4 生成的真实夹具（默认取体积最小的那个 mkv），
  用 `os.link()` 建**硬链接**；跨设备时回退为复制。这样 1 万个文件都是真的能被
  `ffprobe` 打开的 mkv，而磁盘只多出目录项的开销。
- 不用 A4 的 `generate.py` 逐个调 ffmpeg：那不是 A8 要测的东西，而且 1 万次 ffmpeg
  启动会把测量时间淹没在生成时间里（实测一个 A4 文件约 0.15 s，1 万个约 25 分钟）。

目录布局按 MediaTree 的真实扫描路径组织（`os.walk` + `folder_levels`）：

    <out>/Movies/<year>/<code> <title> (<year>)/<code> <title> (<year>).mkv
    <out>/Series/<show>/Season <N>/<show> S<NN>E<MM>.mkv
    <out>/Anime/<release-group> <title>/<release-group> <title> - <NN> [...].mkv
    <out>/JAV/<CODE>/<CODE>.mkv

每个"文件夹"（MediaTree 里一个 `folder_levels`）放 1 个视频，总共 N 个文件 = N 个文件夹，
这样"扫描 1 万个文件"与"刮削 1 万个文件夹"是同一份语料。

mtime 全部固定，`-` 可复现：同一 `--files/--seed` 生成的目录树，`MANIFEST.json` 里的
`tree_sha256` 一致。

用法：

    python3.11 tools/golden/perf_corpus.py --out /tmp/a8-corpus/10k --files 10000
    python3.11 tools/golden/perf_corpus.py --out /tmp/a8-corpus/47 --from-fixtures fixtures/media
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import shutil
import sys
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
FIXED_MTIME = 1577836800  # 2020-01-01T00:00:00Z，与 A4 一致
DEFAULT_VIDEO = (
    "fixtures/media/Movies/2021/沙丘 Dune (2021)/沙丘 Dune (2021) - 2160p.mkv"
)

# ---------------------------- 刮削吞吐用的可回放语料 ----------------------------
# A7 的 tape 只录了下面这些"能一次命中"的上游请求（见 fixtures/upstream/tape.jsonl）：
#   - /find/tt0133093  → movie 603 详情（append_to_response 版本）
#   - /movie/603?append_to_response=... （search_backdrops 用）
#   - /search/movie?query=Dune / 千与千寻（但这两个的详情没录，会 miss）
#   - /tv/1399 全链路（季集、图片、视频、关键词、评论）
#   - Bangumi /v0/subjects/8 详情
# 所以刮削吞吐语料只能用这四种"文件夹名"，否则每一条都会撞 OfflineMissError，
# 测出来的就不是吞吐而是失败率。A7 的补录不在 A8 范围内（06 红线 1），
# 这一点在 baseline.md 里如实标注。
SCRAPE_IMDB_ID = "tt0133093"          # → TMDB movie 603（黑客帝国）
SCRAPE_TMDB_ID = "603"
SCRAPE_TV_ID = "1399"
SCRAPE_BANGUMI_ID = "8"

RELEASE_GROUPS = ["[VCB-Studio]", "[ANi]", "[Lilith-Raws]", "[Nekomoe kissaten]", "[Moozzi2]"]
ANIME_TITLES = [
    "Sousou no Frieren",
    "Bocchi the Rock",
    "Made in Abyss",
    "Violet Evergarden",
    "Shirobako",
    "Mushishi",
    "Monogatari Series",
    "Hibike Euphonium",
]
MOVIE_TITLES = [
    "The Matrix",
    "Dune",
    "Interstellar",
    "Blade Runner 2049",
    "Arrival",
    "Inception",
    "The Grand Budapest Hotel",
    "Whiplash",
    "La La Land",
    "Parasite",
    "Spirited Away",
    "Your Name",
]
MOVIE_TITLES_YEARS = [1999, 2003, 2010, 2014, 2017, 2019, 2021, 2022, 2023, 2024]
SHOW_TITLES = [
    "Chernobyl",
    "The Wire",
    "Breaking Bad",
    "Dark",
    "Severance",
    "Better Call Saul",
    "Fleabag",
    "The Expanse",
]
JAV_STUDIOS = ["SNIS", "ABP", "SSIS", "MIDE", "IPX", "PRED", "STARS"]
CJK_DIRS = ["中文目录", "电视剧", "第一季", "电影"]

def _tree_sha256(root: Path) -> tuple[str, int, int]:
    """整树（相对路径 + 内容 sha256 + 大小）的稳定摘要。"""
    h = hashlib.sha256()
    files = 0
    total_bytes = 0
    for path in sorted(p for p in root.rglob("*") if p.is_file() and p.name != "MANIFEST.json"):
        rel = path.relative_to(root).as_posix()
        data = path.read_bytes()
        h.update(rel.encode("utf-8"))
        h.update(hashlib.sha256(data).digest())
        h.update(str(len(data)).encode())
        files += 1
        total_bytes += len(data)
    return h.hexdigest(), files, total_bytes


def _place(src: Path, dest: Path, mode: str) -> str:
    dest.parent.mkdir(parents=True, exist_ok=True)
    if mode == "hardlink":
        try:
            os.link(src, dest)
            return "hardlink"
        except OSError:
            mode = "copy"
    shutil.copyfile(src, dest)
    return "copy"


def _specs(count: int, seed: int) -> list[tuple[str, str]]:
    """返回 [(folder_levels, filename)]，保证恰好 count 条且互不重复。

    每个"文件夹"只放 1 个视频，因此 count 个文件 = count 个 folder_levels，
    "扫描 1 万个文件"与"刮削 1 万个文件夹"用的是同一份语料。

    用**确定性索引**而不是随机去重：随机 + `while len<count` 会在组合空间用尽时死循环
    （第一版就这样挂住了）。这里每个桶的文件名带全局序号，组合空间由序号本身保证无限。
    """
    specs: list[tuple[str, str]] = []
    movies = count // 4
    series = count // 4
    anime = count // 4
    jav = count - movies - series - anime

    for i in range(movies):
        year = MOVIE_TITLES_YEARS[i % len(MOVIE_TITLES_YEARS)]
        title = MOVIE_TITLES[i % len(MOVIE_TITLES)]
        kind = "电影" if i % 5 == 0 else "Movies"
        folder = f"{kind}/{year}/{title} ({year}) [{i:05d}]"
        specs.append((folder, f"{title}.{year}.1080p.BluRay.x264.{i:05d}.mkv"))

    for i in range(series):
        show = SHOW_TITLES[i % len(SHOW_TITLES)]
        season = i % 4 + 1
        episode = i // len(SHOW_TITLES) % 24 + 1
        kind = "剧集" if i % 5 == 0 else "Series"
        folder = f"{kind}/{show} [{i:05d}]/Season {season}"
        specs.append((folder, f"{show} S{season:02d}E{episode:02d}.{i:05d}.mkv"))

    for i in range(anime):
        group = RELEASE_GROUPS[i % len(RELEASE_GROUPS)]
        title = ANIME_TITLES[i % len(ANIME_TITLES)]
        episode = i // len(ANIME_TITLES) % 12 + 1
        kind = "新番" if i % 5 == 0 else "Anime"
        folder = f"{kind}/{group} {title} [{i:05d}]"
        specs.append((
            folder,
            f"{group} {title} - {episode:02d} [1080p][Baha][WEB-DL][AAC AVC][CHT].{i:05d}.mkv",
        ))

    for i in range(jav):
        studio = JAV_STUDIOS[i % len(JAV_STUDIOS)]
        number = i % 900 + 1
        code = f"{studio}-{number:03d}"
        folder = f"JAV/{code} [{i:05d}]"
        specs.append((folder, f"{code}.{i:05d}.mkv"))

    return specs


def _specs_scrape(count: int) -> list[tuple[str, str]]:
    """刮削吞吐语料：**每一个文件夹都能在 A7 回放表里命中**。

    实测发现只有 `[imdbid-tt0133093]` 这一种命名能完整走完 tmdb_movie 链
    （/find/tt0133093 → /movie/603 详情 → 海报 /w500/eMurN09...jpg 全部有录制）。
    其他两种看着也"有录制"，实际会断在别处，逐条记录在 baseline.md：

    - `[tmdbid=tv:1399]`：会被 tmdb_movie 当成 **movie id 1399** 去查详情，
      而 tape 里只有 `/tv/1399`，于是 miss → 这一条永远失败；
    - `[tmdbid=603]` 能成功，但走的是 search_backdrops 的 append 版本，
      与 imdb 路径重复，没有额外信息量。

    所以语料只保留能全命中的形态，并在文件夹名上保留真实感的多样性
    （年份、标题、发布组、中文路径）。这样测出来的才是"上游已就绪时的本地吞吐"，
    而不是把回放表覆盖不足算进 Python 的账上。
    """
    specs: list[tuple[str, str]] = []
    for i in range(count):
        year = MOVIE_TITLES_YEARS[i % len(MOVIE_TITLES_YEARS)]
        title = MOVIE_TITLES[i % len(MOVIE_TITLES)]
        kind = "电影" if i % 5 == 0 else "Movies"
        folder = f"{kind}/{year}/{title} ({year}) [imdbid-{SCRAPE_IMDB_ID}] [{i:05d}]"
        specs.append((folder, f"{title}.{year}.1080p.BluRay.x264.{i:05d}.mkv"))
    return specs


def _specs_from_fixtures(fixtures: Path) -> list[tuple[str, str]]:
    """整棵树原样镜像（含字幕 / nfo / 图片），用于小规模对照。"""
    specs = []
    for path in sorted(p for p in fixtures.rglob("*") if p.is_file()):
        if path.name == "MANIFEST.json" and path.parent == fixtures:
            continue
        rel = path.relative_to(fixtures)
        specs.append((str(rel.parent), path.name))
    return specs


def build(out: Path, count: int, video: Path, seed: int, mode: str,
          fixtures: Path | None = None, prefix: str = "", kind: str = "generic",
          mtime: int = FIXED_MTIME) -> dict:
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True, exist_ok=True)
    started = time.time()

    if fixtures is not None:
        specs = _specs_from_fixtures(fixtures)
        source_for = {}
        for folder, name in specs:
            source_for[f"{folder}/{name}"] = fixtures / folder / name
        place_mode = mode
    elif kind == "scrape":
        specs = _specs_scrape(count)
        source_for = {f"{folder}/{name}": video for folder, name in specs}
        place_mode = mode
    else:
        specs = _specs(count, seed)
        source_for = {f"{folder}/{name}": video for folder, name in specs}
        place_mode = mode

    placements: dict[str, int] = {}
    for folder, name in specs:
        rel_folder = f"{prefix}/{folder}" if prefix else folder
        dest = out / rel_folder / name
        used = _place(source_for[f"{folder}/{name}"], dest, place_mode)
        placements[used] = placements.get(used, 0) + 1

    # mtime 固定：先文件后目录（写子项会刷新父目录 mtime），与 A4 的做法一致
    all_entries = sorted(out.rglob("*"), key=lambda p: len(p.parts), reverse=True)
    for path in all_entries:
        os.utime(path, (mtime, mtime), follow_symlinks=False)
    os.utime(out, (mtime, mtime))

    tree_sha, files, total_bytes = _tree_sha256(out)
    dirs = sum(1 for p in out.rglob("*") if p.is_dir())
    manifest = {
        "tool": "tools/golden/perf_corpus.py",
        "purpose": "A8 性能基线语料（批量模式，补 A4 未实现的批量生成）",
        "baseline_commit": BASELINE_COMMIT,
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "elapsed_seconds": round(time.time() - started, 3),
        "seed": seed,
        "requested_files": count,
        "files": files,
        "dirs": dirs,
        "total_bytes": total_bytes,
        "largest_file_bytes": max((p.stat().st_size for p in out.rglob("*") if p.is_file()), default=0),
        "fixed_mtime": mtime,
        "placement": placements,
        "media_source": str(video.relative_to(REPO_ROOT)) if video and video.is_relative_to(REPO_ROOT) else str(video),
        "tree_sha256": tree_sha,
        "layout_prefixes": sorted({folder.split("/")[0] for folder, _ in specs}),
        "kind": kind,
    }
    if fixtures is not None:
        manifest["media_source"] = f"fixtures ({fixtures.name}) 原样复制"
        manifest["source"] = "fixtures"
    (out / "MANIFEST.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    os.utime(out / "MANIFEST.json", (mtime, mtime))
    return manifest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="A8 性能基线语料生成器（批量模式）")
    parser.add_argument("--out", required=True, help="输出目录（会被完全重建）")
    parser.add_argument("--files", type=int, default=10000, help="文件数 = 文件夹数，默认 10000")
    parser.add_argument("--seed", type=int, default=20261021)
    parser.add_argument("--video-source", default=str(REPO_ROOT / DEFAULT_VIDEO),
                        help="媒体源文件（默认取 A4 最小的 mkv）")
    parser.add_argument("--placement", choices=["hardlink", "copy"], default="hardlink")
    parser.add_argument("--mtime", type=int, default=FIXED_MTIME,
                        help="固定 mtime（默认与 A4 一致，1577836800）")
    parser.add_argument("--from-fixtures", default="",
                        help="改为镜像 A4 的 fixtures/media 目录结构（小规模对照用）")
    parser.add_argument("--kind", choices=["generic", "scrape"], default="generic",
                        help="generic=扫描吞吐语料；scrape=每个文件夹都能命中 A7 回放表的刮削语料")
    parser.add_argument("--prefix", default="Library",
                        help="全部内容放进这个一级目录（默认 Library），使 MEDIA_ROOT 下只有一个 "
                             "media_root；传空字符串则保留 Movies/Series/Anime/JAV 四个一级目录")
    args = parser.parse_args(argv)

    out = Path(args.out).expanduser().resolve()
    if args.from_fixtures:
        fixtures = Path(args.from_fixtures).expanduser().resolve()
        if not fixtures.is_dir():
            print(f"perf-corpus: 夹具目录不存在: {fixtures}", file=sys.stderr)
            return 2
        manifest = build(out, 0, None, args.seed, args.placement, fixtures=fixtures,
                         prefix=args.prefix, mtime=args.mtime)  # type: ignore[arg-type]
    else:
        video = Path(args.video_source).expanduser().resolve()
        if not video.is_file():
            print(f"perf-corpus: 媒体源文件不存在: {video}", file=sys.stderr)
            return 2
        manifest = build(out, args.files, video, args.seed, args.placement,
                         prefix=args.prefix, kind=args.kind, mtime=args.mtime)

    print(
        "perf-corpus: 生成完成 "
        f"files={manifest['files']} dirs={manifest['dirs']} "
        f"bytes={manifest['total_bytes']} largest={manifest['largest_file_bytes']} "
        f"placement={manifest['placement']} tree_sha256={manifest['tree_sha256']} "
        f"elapsed={manifest['elapsed_seconds']}s"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
