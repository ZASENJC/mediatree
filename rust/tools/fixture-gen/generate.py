#!/usr/bin/env python3.11
"""A4 · 夹具媒体生成器。

用 ffmpeg 离线生成 Rust 重构测试所需的夹具媒体（画面 / 音频 / 字幕 / 元数据），
产出 ``fixtures/media/`` 与 ``fixtures/media/MANIFEST.json``。

设计约束（详见 docs/rust-refactor/lanes/A/A4.md）：

* **逐字节可复现**：所有 ffmpeg 调用都带 ``-fflags +bitexact -flags +bitexact``
  （输入侧与输出侧各一次）、``-map_metadata -1``、``-threads 1``，并以
  ``TZ=UTC`` / ``LC_ALL=C`` 运行。实测 mp4 与 mkv 都能做到 sha256 稳定；
  mkv 必须把 bitexact 放在**输出侧**，否则 Cluster 里会写入随机元素。
* **mtime 固定**：生成结束后把所有文件与目录的 mtime 显式设为
  ``FIXED_MTIME_EPOCH``（2020-01-01T00:00:00Z）。``08-verification.md`` 第 3 节
  要求金标不依赖 mtime；而 ``scanner.scan_media`` 用**目录** mtime 推导
  ``created_at``，所以目录也必须固定，且必须放在文件之后设置。
* **完全离线**：ffmpeg 一律带 ``-protocol_whitelist file,pipe``，输入只来自
  lavfi 合成源与仓库内的文本文件，任何网络协议都会被拒绝。
* **单文件 < 1 MiB**：2 秒时长 + 极低码率，实测每个媒体文件 10–20 KiB。

样本清单不写死在代码里：``samples.json``（文件名 / 目录名 / 字幕文本）与
``presets.json``（编码组合）是独立数据文件，B1/B2 定稿后直接回填。
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[2]
DEFAULT_OUT = REPO_ROOT / "fixtures" / "media"

SCHEMA_VERSION = 1
CARD = "A4"
BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"

# 2020-01-01T00:00:00Z：与仓库任何真实文件的 mtime 都不同，便于识别“夹具时间”。
FIXED_MTIME_EPOCH = 1577836800
FIXED_MTIME_ISO = "2020-01-01T00:00:00Z"

MAX_FILE_BYTES = 1024 * 1024

FFMPEG = shutil.which("ffmpeg") or "ffmpeg"
FFPROBE = shutil.which("ffprobe") or "ffprobe"

# 由仓库维护、不由本脚本产出的文件（不进入 MANIFEST.files）。
REPO_OWNED = {"MANIFEST.json", ".gitkeep"}

# 操作系统 / 编辑器在夹具目录里留下的垃圾文件。绝不进清单、绝不计入 sha256：
# ``.DS_Store`` 由 macOS Finder 生成且被仓库 .gitignore 忽略，如果把它写进
# MANIFEST，那么「仓库内生成」与「干净 checkout」就会不一致（A5 实测踩到）。
OS_JUNK = {".DS_Store", "Thumbs.db", "desktop.ini"}


def is_os_junk(relative: str) -> bool:
    return Path(relative).name in OS_JUNK

# 逐字节复现所需的公共参数：输入侧与输出侧都必须带 bitexact。
BITEXACT = ["-fflags", "+bitexact", "-flags", "+bitexact"]
# 只允许文件与管道协议。lavfi 是虚拟 demuxer，不走协议栈，仍然可用。
NO_NETWORK = ["-protocol_whitelist", "file,pipe"]

VIDEO_SUFFIXES = {".mp4", ".mkv"}
IMAGE_SUFFIXES = {".jpg", ".jpeg", ".png"}
SUBTITLE_SUFFIXES = {".srt", ".ass", ".ssa", ".vtt"}

# 生成器自己写出来的编码，用于 external subtitle 的覆盖归类。
ENCODING_BUCKETS = {
    "gbk": "subtitle:external-gbk",
    "big5": "subtitle:external-big5",
    "utf-16": "subtitle:external-utf-16",
    "utf-8-sig": "subtitle:external-utf-8-bom",
    "utf-8": "subtitle:external-utf-8",
}

IMAGE_STYLE = {
    "poster": (64, 96, "0x2b3a55"),
    "fanart": (160, 90, "0x1f6f8b"),
    "episode_still": (160, 90, "0x8b1f4f"),
}

# 每种编码在磁盘上的可辨识特征，写进 MANIFEST，供 Rust 侧断言。
ENCODING_FINGERPRINT = {
    "utf-8": {"bom": "", "note": "无 BOM"},
    "utf-8-sig": {"bom": "efbbbf", "note": "UTF-8 with BOM"},
    "utf-16": {"bom": "fffe", "note": "UTF-16 LE with BOM"},
    "gbk": {"bom": "", "note": "GBK，无 BOM"},
    "big5": {"bom": "", "note": "Big5，无 BOM"},
}


# ── 基础工具 ────────────────────────────────────────────────────────────────


def build_env() -> dict[str, str]:
    env = dict(os.environ)
    env["TZ"] = "UTC"
    env["LC_ALL"] = "C"
    env["LANG"] = "C"
    env["SOURCE_DATE_EPOCH"] = str(FIXED_MTIME_EPOCH)
    env.pop("FFREPORT", None)
    return env


def run(cmd: list[str], env: dict[str, str], what: str) -> bytes:
    proc = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if proc.returncode != 0:
        raise SystemExit(
            f"fixture-gen: {what} 失败（exit {proc.returncode}）\n"
            f"  命令: {' '.join(cmd)}\n"
            f"  stderr:\n{proc.stderr.decode('utf-8', 'replace')}"
        )
    return proc.stdout


def tool_version(binary: str, env: dict[str, str]) -> str:
    out = run([binary, "-hide_banner", "-version"], env, f"{binary} -version")
    first = out.decode("utf-8", "replace").splitlines()[0]
    parts = first.split()
    return parts[2] if len(parts) > 2 else first


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 16), b""):
            digest.update(chunk)
    return digest.hexdigest()


def rel(path: Path, out_dir: Path) -> str:
    return path.relative_to(out_dir).as_posix()


def iso_utc(epoch: int) -> str:
    return datetime.datetime.fromtimestamp(epoch, datetime.timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ"
    )


# ── ffmpeg 调用 ─────────────────────────────────────────────────────────────


def make_video(
    target: Path,
    preset: dict,
    global_cfg: dict,
    embedded: list[dict],
    out_dir: Path,
    env: dict[str, str],
) -> None:
    """按预设生成一个视频；``embedded`` 中的字幕在本次封装时一起写进容器。"""
    duration = global_cfg["duration"]
    ext = target.suffix.lower()

    cmd = [FFMPEG, "-hide_banner", "-nostdin", "-loglevel", "error", "-y"]
    cmd += NO_NETWORK + BITEXACT
    cmd += [
        "-f",
        "lavfi",
        "-i",
        f"testsrc2=size={global_cfg['size']}:rate={global_cfg['rate']}:duration={duration}",
    ]
    cmd += [
        "-f",
        "lavfi",
        "-i",
        "sine=frequency={freq}:sample_rate={sr}:duration={dur}".format(
            freq=global_cfg["audio_frequency"],
            sr=preset["audio_rate"],
            dur=duration,
        ),
    ]

    for item in embedded:
        cmd += ["-f", item["codec"], "-i", str(out_dir / item["file"])]

    cmd += ["-map", "0:v:0", "-map", "1:a:0"]
    for index in range(len(embedded)):
        cmd += ["-map", f"{index + 2}:s:0"]

    cmd += ["-c:v", preset["video_codec"], *preset["video_args"], "-threads", "1"]
    cmd += [
        "-c:a",
        preset["audio_codec"],
        "-b:a",
        preset["audio_bitrate"],
        "-ac",
        global_cfg["audio_channels"],
        "-ar",
        preset["audio_rate"],
    ]
    for index, item in enumerate(embedded):
        codec = "ass" if item["codec"] == "ass" else "subrip"
        cmd += [f"-c:s:{index}", codec]
        cmd += [f"-metadata:s:s:{index}", f"language={item['language']}"]

    cmd += ["-map_metadata", "-1", "-map_chapters", "-1"]

    if ext == ".mp4":
        if embedded:
            raise SystemExit(
                f"fixture-gen: {rel(target, out_dir)} 是 mp4 容器但要求内嵌字幕；"
                "mp4 不支持 ass/subrip 字幕轨，请在 samples.json 里改用 .mkv"
            )
        cmd += ["-movflags", "+faststart"]
    elif ext != ".mkv":
        raise SystemExit(f"fixture-gen: 未支持的容器扩展名 {ext}（{rel(target, out_dir)}）")

    cmd += BITEXACT
    cmd += [str(target)]
    run(cmd, env, f"生成 {rel(target, out_dir)}")


def make_image(target: Path, width: int, height: int, color: str, env: dict[str, str]) -> None:
    cmd = [FFMPEG, "-hide_banner", "-nostdin", "-loglevel", "error", "-y"]
    cmd += NO_NETWORK + BITEXACT
    cmd += ["-f", "lavfi", "-i", f"color=c={color}:s={width}x{height}:d=1"]
    cmd += ["-frames:v", "1", "-q:v", "31", "-update", "1"]
    cmd += BITEXACT
    cmd += [str(target)]
    run(cmd, env, f"生成图片 {target.name}")


def probe(path: Path, env: dict[str, str]) -> dict:
    raw = run(
        [
            FFPROBE,
            "-v",
            "error",
            "-hide_banner",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
            str(path),
        ],
        env,
        f"ffprobe {path.name}",
    )
    data = json.loads(raw.decode("utf-8"))

    streams = []
    for stream in data.get("streams", []):
        entry = {
            "index": stream.get("index"),
            "type": stream.get("codec_type"),
            "codec": stream.get("codec_name"),
        }
        if entry["type"] == "video":
            entry["width"] = stream.get("width")
            entry["height"] = stream.get("height")
        elif entry["type"] == "audio":
            entry["channels"] = stream.get("channels")
            entry["sample_rate"] = stream.get("sample_rate")
        elif entry["type"] == "subtitle":
            entry["language"] = (stream.get("tags") or {}).get("language")
        streams.append(entry)

    fmt = data.get("format", {})
    return {
        "format": fmt.get("format_name"),
        "duration": fmt.get("duration"),
        "streams": streams,
    }


# ── 文本 / 图片类产物 ──────────────────────────────────────────────────────


def write_text(path: Path, text: str, encoding: str) -> dict:
    raw = text.encode(encoding)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(raw)
    fingerprint = ENCODING_FINGERPRINT.get(encoding, {})
    # 记录哪些编码能“原样”解回同一段文本：GBK 同时是合法 gb18030，
    # Big5 则不会被 gb18030 解回原文——这正是 B7 要验证的区分点。
    roundtrip = []
    for probe_encoding in ("utf-8-sig", "utf-8", "utf-16", "gb18030", "gbk", "big5"):
        try:
            if raw.decode(probe_encoding) == text:
                roundtrip.append(probe_encoding)
        except UnicodeError:
            continue
    return {
        "declared_encoding": encoding,
        "bytes": len(raw),
        "bom": fingerprint.get("bom", ""),
        "encoding_note": fingerprint.get("note", ""),
        "roundtrip_encodings": roundtrip,
    }


def nfo_xml(meta: dict) -> str:
    lines = [f"<{meta['nfo_type']}>"]
    lines.append(f"  <title>{meta['title']}</title>")
    if meta.get("original_title"):
        lines.append(f"  <originaltitle>{meta['original_title']}</originaltitle>")
    lines.append(f"  <year>{meta['year']}</year>")
    if meta.get("premiered"):
        lines.append(f"  <premiered>{meta['premiered']}</premiered>")
    if meta.get("rating") is not None:
        lines.append(f"  <rating>{meta['rating']}</rating>")
    if meta.get("runtime") is not None:
        lines.append(f"  <runtime>{meta['runtime']}</runtime>")
    if meta.get("plot"):
        lines.append(f"  <plot>{meta['plot']}</plot>")
    for genre in meta.get("genres") or []:
        lines.append(f"  <genre>{genre}</genre>")
    if meta.get("director"):
        lines.append(f"  <director>{meta['director']}</director>")
    if meta.get("studio"):
        lines.append(f"  <studio>{meta['studio']}</studio>")
    for actor in meta.get("actors") or []:
        lines.append("  <actor>")
        lines.append(f"    <name>{actor}</name>")
        lines.append("  </actor>")
    lines.append(f"</{meta['nfo_type']}>")
    return "\n".join(lines) + "\n"


def ass_wrap(dialogue: str) -> str:
    return (
        "[Script Info]\n"
        "ScriptType: v4.00+\n"
        "PlayResX: 320\n"
        "PlayResY: 180\n"
        "WrapStyle: 0\n"
        "ScaledBorderAndShadow: yes\n"
        "\n"
        "[V4+ Styles]\n"
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, "
        "BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, "
        "BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n"
        "Style: Default,Arial,16,&H00FFFFFF,&H000000FF,&H00000000,&H64000000,"
        "0,0,0,0,100,100,0,0,1,1,0,2,10,10,10,1\n"
        "\n"
        "[Events]\n"
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
        f"{dialogue.rstrip()}\n"
    )


# ── 主流程 ─────────────────────────────────────────────────────────────────


def load_json(path: Path) -> dict:
    with path.open("r", encoding="utf-8") as handle:
        return json.load(handle)


def prepare_out(out_dir: Path, force: bool) -> None:
    if out_dir.exists():
        leftovers = [p for p in out_dir.iterdir() if p.name not in REPO_OWNED]
        if leftovers and not force:
            raise SystemExit(
                f"fixture-gen: 输出目录非空（{len(leftovers)} 项）：{out_dir}\n"
                "  干净环境要求空目录；加 --force 清空后再生成。"
            )
        if force:
            for item in leftovers:
                if item.is_dir():
                    shutil.rmtree(item)
                else:
                    item.unlink()
    out_dir.mkdir(parents=True, exist_ok=True)


def generate(out_dir: Path, force: bool) -> dict:
    env = build_env()
    samples = load_json(HERE / "samples.json")
    presets_cfg = load_json(HERE / "presets.json")

    prepare_out(out_dir, force)

    global_cfg = presets_cfg["_meta"]["global"]
    presets = presets_cfg["presets"]

    # 1) 目录（中文路径、Season 目录、sp、空目录等）。
    for entry in samples["dirs"]:
        target_dir = out_dir / entry["directory"]
        target_dir.mkdir(parents=True, exist_ok=True)
        # 空目录在 git 里无法被跟踪（`git clone` 后消失，MANIFEST 声明 36 个目录、
        # 磁盘只剩 35 个，扫描结果就会不一致）。放一个 .gitkeep 占位；它在
        # REPO_OWNED 里，因此不进 MANIFEST、也不影响扫描。
        (target_dir / ".gitkeep").write_bytes(b"")

    # 2) 内嵌字幕的源文件：先落到 .staging，作为 ffmpeg 的 -f ass/-f srt 输入。
    staging = out_dir / ".staging"
    staging.mkdir(parents=True, exist_ok=True)
    embedded_by_video: dict[str, list[dict]] = {}
    for entry in samples["subtitles_embedded"]:
        source = staging / f"{len(embedded_by_video)}-{len(embedded_by_video.get(entry['video'], []))}.{entry['codec']}"
        text = entry["text"]
        if not text.endswith("\n"):
            text += "\n"
        if entry["codec"] == "ass" and not text.lstrip().startswith("[Script Info]"):
            text = ass_wrap(text)
        source.write_bytes(text.encode("utf-8"))
        item = {
            "codec": entry["codec"],
            "language": entry["language"],
            "file": source.relative_to(out_dir).as_posix(),
        }
        embedded_by_video.setdefault(entry["video"], []).append(item)

    # 3) 视频。内嵌字幕在封装时一起写入，避免二次 remux 引入不确定元数据。
    for entry in samples["videos"]:
        target = out_dir / entry["path"]
        target.parent.mkdir(parents=True, exist_ok=True)
        make_video(
            target,
            presets[entry["preset"]],
            global_cfg,
            embedded_by_video.get(entry["path"], []),
            out_dir,
            env,
        )
    shutil.rmtree(staging)

    # 4) 元数据文件：nfo / 损坏 nfo / poster / fanart / 剧照。
    for entry in samples["metadata_files"]:
        target = out_dir / entry["path"]
        target.parent.mkdir(parents=True, exist_ok=True)
        kind = entry["kind"]
        if kind == "nfo":
            target.write_bytes(nfo_xml(entry).encode("utf-8"))
        elif kind == "nfo_corrupt":
            target.write_bytes(entry["content"].encode("utf-8"))
        elif kind in IMAGE_STYLE:
            width, height, color = IMAGE_STYLE[kind]
            make_image(target, width, height, color, env)
        else:
            raise SystemExit(f"fixture-gen: 未知元数据类型 {kind}")

    # 5) 占位文件。
    for entry in samples["synthetic_files"]:
        target = out_dir / entry["path"]
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(entry.get("content", "").encode("utf-8"))

    # 6) 外挂字幕：四种编码 + 外挂 ASS。
    external_details: dict[str, dict] = {}
    for entry in samples["subtitles_external"]:
        target = out_dir / entry["path"]
        text = entry["text"]
        if (entry.get("format") or Path(entry["path"]).suffix.lstrip(".")) == "ass":
            if not text.lstrip().startswith("[Script Info]"):
                text = ass_wrap(text)
        if not text.endswith("\n"):
            text += "\n"
        external_details[entry["path"]] = write_text(target, text, entry["encoding"])

    # 7) 固定 mtime：先文件，再目录（由深到浅；写子项会刷新父目录 mtime）。
    for path in sorted(out_dir.rglob("*"), key=lambda p: p.as_posix()):
        if is_os_junk(rel(path, out_dir)):
            continue
        if path.is_file():
            os.utime(path, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
    dirs = [p for p in out_dir.rglob("*") if p.is_dir() and not is_os_junk(rel(p, out_dir))]
    dirs.sort(key=lambda p: len(p.parts), reverse=True)
    for path in dirs:
        os.utime(path, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))

    # 8) 清单：按路径排序、UTF-8、sha256 + 真实 ffprobe 结果 + 目录清单。
    declared_kind = {entry["path"]: entry["kind"] for entry in samples["metadata_files"]}
    files: list[dict] = []
    for path in sorted(out_dir.rglob("*"), key=lambda p: rel(p, out_dir)):
        if not path.is_file():
            continue
        relative = rel(path, out_dir)
        if relative in REPO_OWNED or Path(relative).name in REPO_OWNED or is_os_junk(relative):
            continue
        stat = path.stat()
        entry: dict = {
            "path": relative,
            "size": stat.st_size,
            "sha256": sha256_file(path),
            "mtime_epoch": int(stat.st_mtime),
            "mtime_iso_utc": iso_utc(int(stat.st_mtime)),
        }
        suffix = path.suffix.lower()
        if suffix in VIDEO_SUFFIXES:
            entry["kind"] = "video"
            entry["probe"] = probe(path, env)
        elif suffix in IMAGE_SUFFIXES:
            entry["kind"] = "image"
        elif suffix == ".nfo":
            # 损坏的 NFO 靠 samples.json 里的声明区分，不靠猜测。
            entry["kind"] = (
                "nfo_corrupt" if declared_kind.get(relative) == "nfo_corrupt" else "nfo"
            )
        elif suffix in SUBTITLE_SUFFIXES:
            entry["kind"] = "subtitle"
            entry["encoding"] = external_details.get(
                relative, {"declared_encoding": "utf-8", "encoding_note": "embedded source"}
            )
        else:
            entry["kind"] = "placeholder"

        if entry["size"] >= MAX_FILE_BYTES:
            raise SystemExit(
                f"fixture-gen: {relative} 大小 {entry['size']} 字节，超过 1 MiB 上限"
            )
        files.append(entry)

    directories = sorted(
        rel(p, out_dir) for p in out_dir.rglob("*") if p.is_dir() and not is_os_junk(rel(p, out_dir))
    )

    manifest = {
        "schema_version": SCHEMA_VERSION,
        "card": CARD,
        "baseline_commit": BASELINE_COMMIT,
        "generated_by": {
            "script": "rust/tools/fixture-gen/generate.py",
            "samples": "rust/tools/fixture-gen/samples.json",
            "presets": "rust/tools/fixture-gen/presets.json",
            "canonical_command": (
                "python3.11 rust/tools/fixture-gen/generate.py --out fixtures/media --force"
            ),
            "reproducibility_command": "bash rust/tools/fixture-gen/check-reproducible.sh",
            "verify_command": (
                "python3.11 rust/tools/fixture-gen/verify.py --manifest fixtures/media/MANIFEST.json"
            ),
            "ffmpeg_version": tool_version(FFMPEG, env),
            "ffprobe_version": tool_version(FFPROBE, env),
            "python_version": ".".join(str(x) for x in sys.version_info[:3]),
            "timezone": "UTC",
            "locale": "C",
        },
        "reproducibility": {
            "bitexact_both_sides": True,
            "single_threaded": True,
            "map_metadata": "-1",
            "protocol_whitelist": "file,pipe",
            "fixed_mtime_epoch": FIXED_MTIME_EPOCH,
            "fixed_mtime_iso_utc": FIXED_MTIME_ISO,
            "note": "所有 FFmpeg 输出都做字节级复现；mtime 显式固定，不依赖生成时刻",
        },
        "limits": {
            "max_file_bytes": MAX_FILE_BYTES,
            "largest_file_bytes": max(entry["size"] for entry in files),
        },
        "summary": {
            "total_files": len(files),
            "total_bytes": sum(entry["size"] for entry in files),
            "total_directories": len(directories),
        },
        "inputs_sha256": {
            "samples.json": sha256_file(HERE / "samples.json"),
            "presets.json": sha256_file(HERE / "presets.json"),
        },
        "coverage": build_coverage(files),
        "directories": directories,
        "files": files,
    }
    verify_coverage(manifest["coverage"])

    manifest_path = out_dir / "MANIFEST.json"
    manifest_path.write_bytes(
        (json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n").encode("utf-8")
    )

    # MANIFEST 最后写，再统一固定一次 mtime（含输出根目录）。
    os.utime(manifest_path, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
    os.utime(out_dir, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
    return manifest


def build_coverage(files: list[dict]) -> dict[str, list[str]]:
    """从**实际探测结果**推导覆盖表，而不是抄配置。"""
    coverage: dict[str, list[str]] = {}

    def add(key: str, path: str) -> None:
        coverage.setdefault(key, []).append(path)

    # scan_media 只在 os.walk 到「自身直接含媒体文件」的目录时才执行
    # should_skip_dir 过滤（`if not media_files: continue` 在前面），
    # 所以父目录有没有视频决定了跳过是否生效。
    dirs_with_direct_video = {
        entry["path"].rsplit("/", 1)[0]
        for entry in files
        if entry["kind"] == "video" and "/" in entry["path"]
    }

    for entry in files:
        path = entry["path"]
        parts = path.split("/")
        name = parts[-1]

        probe_data = entry.get("probe") or {}
        streams = probe_data.get("streams") or []
        video_codecs = [s["codec"] for s in streams if s["type"] == "video"]
        audio_codecs = [s["codec"] for s in streams if s["type"] == "audio"]
        sub_codecs = [s["codec"] for s in streams if s["type"] == "subtitle"]

        if video_codecs == ["h264"] and audio_codecs == ["aac"]:
            add("encode:h264+aac", path)
        if video_codecs == ["h264"] and audio_codecs == ["ac3"]:
            add("encode:h264+ac3", path)
        if video_codecs == ["hevc"] and audio_codecs == ["eac3"]:
            add("encode:hevc+eac3", path)
        if "ass" in sub_codecs:
            add("subtitle:embedded-ass", path)
        if "subrip" in sub_codecs:
            add("subtitle:embedded-srt", path)

        encoding = entry.get("encoding") or {}
        declared = encoding.get("declared_encoding")
        if declared in ENCODING_BUCKETS:
            add(ENCODING_BUCKETS[declared], path)
        if entry["kind"] == "subtitle" and name.lower().endswith(".ass"):
            add("subtitle:external-ass", path)

        kind = entry["kind"]
        if kind == "nfo":
            add("metadata:nfo", path)
        if kind == "nfo_corrupt":
            add("metadata:nfo-corrupt", path)
        if name in {"poster.jpg", "poster.png"}:
            add("metadata:poster", path)
        if name in {"fanart.jpg", "fanart.png"}:
            add("metadata:fanart", path)
        if name.endswith((".still.jpg", ".still.png")):
            add("metadata:episode-still", path)

        if parts[0] == "sp":
            add("layout:root-sp", path)
        if "sp" in parts[1:]:
            add("layout:nested-sp", path)
        if any(part.startswith("Season ") for part in parts):
            add("layout:season-dir", path)
        if any(part.lower() == "specials" for part in parts):
            add("layout:specials-dir", path)
        if any(part in {"Subs", "字幕"} for part in parts):
            add("layout:subs-dir", path)
        skip_dir_index = next(
            (i for i, part in enumerate(parts) if part in {".hidden", "__MACOSX"}), None
        )
        if skip_dir_index is not None:
            add("layout:skipped-dir", path)
            # scan_media 只在「当前正在遍历的目录自身直接含媒体文件」时才执行
            # should_skip_dir 过滤（`if not media_files: continue` 在它之前），
            # 所以真正决定跳过是否生效的是 skip 目录的**父目录**。
            walker_relative = "/".join(parts[:skip_dir_index])
            if walker_relative in dirs_with_direct_video:
                add("layout:skipped-dir-effective", path)
            else:
                add("layout:skipped-dir-bypassed", path)
        if any(
            part.startswith(("SNIS-", "ABP")) and any(ch.isdigit() for ch in part)
            for part in parts
        ):
            add("naming:jav-code", path)
        if any(part.startswith(("[VCB-Studio]", "[ANi]")) for part in parts):
            add("naming:release-group", path)
        if any("[tmdbid=" in part for part in parts):
            add("naming:tmdbid-token", path)
        if len(name) >= 200:
            add("naming:long-filename", path)
        if any(any("\u4e00" <= ch <= "\u9fff" for ch in part) for part in parts):
            add("path:cjk", path)
        if any(" " in part for part in parts):
            add("path:space", path)

    return {key: coverage[key] for key in sorted(coverage)}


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
    "layout:skipped-dir",
    "layout:skipped-dir-effective",
    "layout:skipped-dir-bypassed",
    "naming:jav-code",
    "naming:release-group",
    "naming:tmdbid-token",
    "naming:long-filename",
    "path:cjk",
    "path:space",
}


def verify_coverage(coverage: dict[str, list[str]]) -> None:
    missing = sorted(REQUIRED_COVERAGE - set(coverage))
    if missing:
        raise SystemExit(f"fixture-gen: 覆盖项缺失：{missing}")


def restore_mtimes(target_dir: Path) -> int:
    """按 MANIFEST 复原夹具的 mtime。

    git 不保存 mtime，``git clone`` / ``git checkout`` 之后 ``fixtures/media`` 的
    实际 mtime 是 checkout 时刻，而 ``MANIFEST.json`` 里记的是
    ``FIXED_MTIME_EPOCH``。``scanner.scan_media`` 用**目录** mtime 推导
    ``created_at``，所以任何在干净 checkout 上跑扫描 / 金标的卡片（A5、A8、
    C9、E4 …）都必须先调用本命令，否则 ``created_at`` 会随 checkout 时间漂移。
    """
    manifest_path = target_dir / "MANIFEST.json"
    if not manifest_path.is_file():
        raise SystemExit(f"fixture-gen: 找不到 {manifest_path}")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    restored = 0
    for entry in manifest["files"]:
        path = target_dir / entry["path"]
        if path.is_file():
            os.utime(path, (entry["mtime_epoch"], entry["mtime_epoch"]))
            restored += 1
    # 目录必须由深到浅处理：写子项会刷新父目录 mtime。
    dir_entries = sorted(
        manifest["directories"], key=lambda d: len(d.split("/")), reverse=True
    )
    for rel_dir in dir_entries:
        path = target_dir / rel_dir
        if path.is_dir():
            os.utime(path, (FIXED_MTIME_EPOCH, FIXED_MTIME_EPOCH))
            restored += 1
    print(f"fixture-gen: 已复原 {restored} 个文件/目录的 mtime -> {FIXED_MTIME_EPOCH}")
    return restored


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="A4 夹具媒体生成器（离线、可复现）")
    parser.add_argument("--out", default=str(DEFAULT_OUT), help=f"输出目录（默认 {DEFAULT_OUT}）")
    parser.add_argument(
        "--force", action="store_true", help="输出目录非空时先清空再生成（干净环境用）"
    )
    parser.add_argument(
        "--restore-mtimes",
        action="store_true",
        help="只按已有 MANIFEST.json 复原 mtime（git checkout 后必做），不重新生成",
    )
    args = parser.parse_args(argv)

    out_dir = Path(args.out).resolve()
    if args.restore_mtimes:
        restore_mtimes(out_dir)
        return 0

    manifest = generate(out_dir, args.force)

    print(
        "fixture-gen: 生成完成 "
        f"files={manifest['summary']['total_files']} "
        f"dirs={manifest['summary']['total_directories']} "
        f"bytes={manifest['summary']['total_bytes']} "
        f"largest={manifest['limits']['largest_file_bytes']} "
        f"manifest_sha256={sha256_file(out_dir / 'MANIFEST.json')}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
