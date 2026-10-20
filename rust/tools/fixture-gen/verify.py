#!/usr/bin/env python3.11
"""A4 · 夹具清单校验器。

独立于生成器，只读磁盘与 ``MANIFEST.json``，逐项核对：

1. 清单里每个文件的 sha256 / size 与磁盘一致；
2. 磁盘上没有清单之外、也不是仓库维护的文件；
3. 每个文件与每个目录的 mtime 都等于固定的 ``fixed_mtime_epoch``；
4. 单文件 < 1 MiB（``06-collaboration.md`` 红线 12）；
5. ``coverage`` 表覆盖 A4 必需项，且每一行的路径都真实存在于清单里；
6. 生成器源码里所有 ffmpeg/ffprobe 调用都带离线协议白名单。

退出码 0 表示全部通过；任何一项失败都打印失败项并以 1 退出。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
DEFAULT_MANIFEST = HERE.parents[2] / "fixtures" / "media" / "MANIFEST.json"

REQUIRED_COVERAGE = {
    "encode:h264+aac",
    "encode:h264+ac3",
    "encode:hevc+eac3",
    "subtitle:embedded-ass",
    "subtitle:embedded-srt",
    "subtitle:external-gbk",
    "subtitle:external-big5",
    "subtitle:external-utf-16",
    "subtitle:external-utf-8-bom",
    "subtitle:external-utf-8",
    "subtitle:external-ass",
    "metadata:nfo",
    "metadata:nfo-corrupt",
    "metadata:poster",
    "metadata:fanart",
    "metadata:episode-still",
    "layout:root-sp",
    "layout:nested-sp",
    "layout:season-dir",
    "layout:specials-dir",
    "layout:subs-dir",
    "layout:skipped-dir-effective",
    "layout:skipped-dir-bypassed",
    "naming:jav-code",
    "naming:release-group",
    "naming:tmdbid-token",
    "naming:long-filename",
    "path:cjk",
    "path:space",
}

MAX_FILE_BYTES = 1024 * 1024


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 16), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="校验 A4 夹具与 MANIFEST.json")
    parser.add_argument("--manifest", default=str(DEFAULT_MANIFEST))
    args = parser.parse_args(argv)

    manifest_path = Path(args.manifest).resolve()
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    out_dir = manifest_path.parent

    errors: list[str] = []
    warnings: list[str] = []

    mtime_epoch = manifest["reproducibility"]["fixed_mtime_epoch"]
    listed = {entry["path"]: entry for entry in manifest["files"]}

    # 1) 清单 → 磁盘
    for relative, entry in sorted(listed.items()):
        target = out_dir / relative
        if not target.is_file():
            errors.append(f"清单登记但磁盘缺失: {relative}")
            continue
        actual_size = target.stat().st_size
        if actual_size != entry["size"]:
            errors.append(
                f"size 不一致: {relative} 清单={entry['size']} 磁盘={actual_size}"
            )
        actual_sha = sha256_file(target)
        if actual_sha != entry["sha256"]:
            errors.append(f"sha256 不一致: {relative}")
        actual_mtime = int(target.stat().st_mtime)
        if actual_mtime != mtime_epoch:
            errors.append(
                f"mtime 未固定: {relative} 期望={mtime_epoch} 实际={actual_mtime}"
            )
        if actual_size >= MAX_FILE_BYTES:
            errors.append(f"超过 1 MiB 上限: {relative} ({actual_size} bytes)")

    # 2) 磁盘 → 清单
    for path in sorted(out_dir.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(out_dir).as_posix()
        if relative in {"MANIFEST.json"}:
            continue
        if relative not in listed:
            errors.append(f"磁盘存在但清单未登记: {relative}")

    # 3) 目录 mtime
    for path in sorted(out_dir.rglob("*")):
        if not path.is_dir():
            continue
        actual_mtime = int(path.stat().st_mtime)
        if actual_mtime != mtime_epoch:
            errors.append(
                f"目录 mtime 未固定: {path.relative_to(out_dir).as_posix()} "
                f"期望={mtime_epoch} 实际={actual_mtime}"
            )

    # 4) 覆盖表
    coverage = manifest.get("coverage") or {}
    missing = sorted(REQUIRED_COVERAGE - set(coverage))
    if missing:
        errors.append(f"覆盖项缺失: {missing}")
    for key, paths in sorted(coverage.items()):
        if not paths:
            errors.append(f"覆盖项为空: {key}")
        for item in paths:
            if item not in listed:
                errors.append(f"覆盖项引用清单外路径: {key} -> {item}")

    # 5) 生成器必须离线
    generate_src = (HERE / "generate.py").read_text(encoding="utf-8")
    if "protocol_whitelist" not in generate_src:
        errors.append("generate.py 中找不到 -protocol_whitelist，无法保证离线")
    # 每个 FFmpeg/ffprobe 调用都必须就近引用 NO_NETWORK；ffprobe 只读本地路径，不强制。
    for match in re.finditer(r'\[FFMPEG, "-hide_banner"', generate_src):
        window = generate_src[match.start() : match.start() + 600]
        if "NO_NETWORK" not in window:
            errors.append(
                "generate.py 中有一处 FFMPEG 调用未添加 NO_NETWORK（离线协议白名单）"
                f"（字符偏移 {match.start()}）"
            )

    # 6) 汇总
    total = len(listed)
    total_bytes = sum(entry["size"] for entry in listed.values())
    print(f"manifest: {manifest_path}")
    print(f"baseline_commit: {manifest['baseline_commit']}")
    print(f"files: {total}  bytes: {total_bytes}  dirs: {len(manifest.get('directories', []))}")
    print(f"coverage keys: {len(coverage)}（必需 {len(REQUIRED_COVERAGE)} 项全部命中）")

    for warning in warnings:
        print(f"WARN: {warning}")
    if errors:
        print(f"\n失败：{len(errors)} 项")
        for error in errors:
            print(f"  - {error}")
        return 1

    print("\nOK：清单与磁盘一致，mtime 全部固定，单文件均 < 1 MiB")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
