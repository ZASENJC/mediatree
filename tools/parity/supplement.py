"""录制的语料没有覆盖的请求：写在 cases.yaml 里的，加上按 routes.yaml 逐条路由生成的。

`first_run` 从空数据目录开始；`extra` 用旧版扫描好的一份数据，另加一个文件名和字幕都很刁钻的媒体库。
"""

from __future__ import annotations

import functools
import hashlib
import hmac
import json
import os
import re
import shutil
import sqlite3
import sys
import tarfile
import time
from pathlib import Path
from urllib.parse import quote, urlencode

import yaml

from world import FIXED_MTIME, PASSWORD, REPO, USER, World

sys.path.insert(0, str(REPO / "tools/golden"))
import yaml_subset  # noqa: E402

LIBRARY, STILLS = "刁钻 100%", "剧照"
PICTURE = "https://image.tmdb.org/t/p/w500/eMurN09rDC2qeEv3npkUbcJfIXN.jpg"  # 录制里有
SUBTITLE = "1\n00:00:00,100 --> 00:00:01,900\n{}\n\n2\n00:00:02,000 --> 00:00:03,000\n第二行\n"
TRADITIONAL = SUBTITLE.format("繁體中文字幕測試").replace("第二行", "第二行對白")
ASS = "[Script Info]\nTitle: 测试\n\n[Events]\nFormat: Layer, Start, End, Style, Text\n" \
      "Dialogue: 0,0:00:00.10,0:00:01.90,Default,简体中文\n"
SUBTITLES = {
    "utf8.srt": SUBTITLE.format("你好").encode(),
    "crlf.srt": SUBTITLE.format("你好").replace("\n", "\r\n").encode(),
    "utf8-bom.srt": b"\xef\xbb\xbf" + SUBTITLE.format("你好").encode(),
    "utf16le.srt": b"\xff\xfe" + SUBTITLE.format("你好").encode("utf-16-le"),
    "utf16be.srt": b"\xfe\xff" + SUBTITLE.format("你好").encode("utf-16-be"),
    "gbk.srt": SUBTITLE.format("简体中文字幕测试").encode("gbk"),
    "big5.srt": TRADITIONAL.encode("big5"),
    "sjis.srt": SUBTITLE.format("こんにちは、世界").replace("第二行", "二行目").encode("shift_jis"),
    "latin1.srt": SUBTITLE.format("Ça été déjà vu").replace("第二行", "Señor").encode("latin-1"),
    "empty.srt": b"",
    "broken.srt": b"\x00\x01\xff\xfe\x80garbage",
    "ready.vtt": ("WEBVTT\n\n00:00.100 --> 00:01.900\n你好\n").encode(),
    "utf8.ass": ASS.encode(),
    "gbk.ass": ASS.encode("gbk"),
    "old.ssa": ASS.encode(),
}
NAMES = ("100% 完成", "a#b", "what?", "a+b & c", "引号\"'`", "[方括号]{花}", "电影🎬", "反斜杠\\x",
         "分号;逗号,", "%2F编码", "e\u0301 组合字符", "  前后空格  ", "＜全角＞")


def add_media(fixtures: Path) -> None:
    root = fixtures / LIBRARY
    video = fixtures / "media/JAV/SNIS-001/SNIS-001.mkv"
    for name in NAMES:
        folder = root / name
        folder.mkdir(parents=True)
        shutil.copy(video, folder / f"{name}.mkv")
        shutil.copy(fixtures / "media/JAV/SNIS-001/poster.jpg", folder / "poster.jpg")
        (folder / f"{name}.srt").write_bytes(SUBTITLES["utf8.srt"])
    folder = root / "字幕"
    folder.mkdir()
    for name, content in SUBTITLES.items():
        shutil.copy(video, folder / f"{Path(name).stem}-{Path(name).suffix[1:]}.mkv")
        (folder / f"{Path(name).stem}-{Path(name).suffix[1:]}{Path(name).suffix}").write_bytes(content)
    (root / "空文件").mkdir()
    (root / "空文件/空文件.mkv").touch()
    stills = fixtures / STILLS
    for name in ("剧集/剧集 S01E01.mkv", "剧集/剧集 S01E02.mkv", "电影/电影.mkv"):
        (stills / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(video, stills / name)
    for name in ("剧集/剧集 S01E01-thumb.jpg", "电影/电影.jpg"):
        shutil.copy(fixtures / "media/JAV/SNIS-001/poster.jpg", stills / name)
    for path in [*root.rglob("*"), root, *stills.rglob("*"), stills]:
        os.utime(path, (FIXED_MTIME, FIXED_MTIME))


def seed(world: World, name: str) -> Path:
    """旧版扫描好新加的媒体库，两边从同一份结果开始，影片编号就相同。"""
    data = world.corpus_data(name)
    side = world.python(data)
    for root in (str(world.fixtures / LIBRARY), str(world.fixtures / STILLS)):
        for request in (("POST", "/api/library-settings", {"media_root": root, "scraper": "none"}),
                        ("GET", "/api/scan?" + urlencode({"media_root": root}))):
            status, answer = side.call(*request, auth=(USER, PASSWORD))
            if status != 200:
                raise RuntimeError(f"准备数据失败：{request[1]} → {status} {answer!r}")
    side.stop()
    with sqlite3.connect(data / "browser.db") as database:
        database.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        database.execute("UPDATE movies SET javdb_thumbnails=? WHERE path LIKE '%/SNIS-001.mkv'",
                         (json.dumps([PICTURE]),))
        # 刮削过的样子：都有来源封面，第二集的已经被旧版换成了剧照。
        source = "UPDATE movies SET tmdb_id=1, scraper_source='tmdb', cover_remote=? WHERE media_root=?"
        database.execute(source, (PICTURE, str(world.fixtures / STILLS)))
        database.execute("UPDATE movies SET cover_local='4bcf61ea241051a2' WHERE media_root=? "
                         "AND path NOT LIKE '%E02.mkv'", (str(world.fixtures / STILLS),))
    database.close()
    return data


def tokens(data: Path) -> dict[str, str]:
    """两版签名算法和密钥相同（05-data-compat.md §2），可以自己签出已经过期的。"""
    config = json.loads((data / "config.json").read_text())
    secret = f"{config['auth_user']}:{config['auth_password_hash']}".encode()

    def sign(kind: str, seconds: int) -> str:
        payload = f"{kind}:{int(time.time()) + seconds}:parity-nonce"
        return f"{payload}:{hmac.new(secret, payload.encode(), hashlib.sha256).hexdigest()}"

    return {"media": sign("media", 3600), "media-expired": sign("media", -1),
            "auth": sign("auth", 3600), "auth-expired": sign("auth", -1)}


class Requests:
    """把写得简短的请求变成 contract-harness 能读的语料。"""

    def __init__(self, world: World, data: Path | None) -> None:
        self.routes = yaml_subset.load_file(REPO / "contracts/routes.yaml")["routes"]
        self.values = {"media": str(world.fixtures / "media"), "tricky": str(world.fixtures / LIBRARY),
                       "stills": str(world.fixtures / STILLS),
                       "empty": str(world.fixtures / "upstream")}
        self.cases: list[dict] = []
        if data:
            self.values |= {f"token:{name}": token for name, token in tokens(data).items()}
            with sqlite3.connect(f"file:{data / 'browser.db'}?immutable=1", uri=True) as database:
                self.values |= {f"id:{Path(path).name}": str(number) for number, path in
                                database.execute("SELECT id, path FROM movies")}
            database.close()

    def fill(self, value):
        if isinstance(value, dict):
            return {self.fill(key): self.fill(item) for key, item in value.items()}
        if isinstance(value, list):
            return [self.fill(item) for item in value]
        if isinstance(value, str):
            return re.sub(r"<([^<>]+)>", lambda found: self.values[found[1]], value)
        return value

    def add(self, case_id: str, request: str, *, query: dict | None = None, headers: dict | None = None,
            json_body=None, raw: str | None = None, content_type: str = "application/json",
            file: str | None = None, auth: str = "app-basic", rejected: bool = False) -> None:
        method, path = self.fill(request).split(" ", 1)
        path = quote(path, safe="/%?&=:,;+!$'()*@~")
        body = None
        if raw is not None:
            body = {"kind": "raw", "text": raw, "content_type": content_type}
        elif json_body is not None:
            body = {"kind": "json", "json": self.fill(json_body)}
        elif file:
            body = {"kind": "multipart", "files": {"file": {"asset": f"assets/{file}"}}}
        self.cases.append({
            "schema": 1, "seq": len(self.cases) + 1, "case_id": case_id,
            "class": "rejected" if rejected else "normal", "route_id": self.route(method, path.split("?")[0]),
            "request": {"method": method, "path": path, "query": self.fill(query or {}),
                        "headers": self.fill(headers or {}), "auth": auth, "body": body},
            "response": {"status": 0, "headers": {}, "body": None, "error": None},
            "notes": [], "diffs": [], "volatile": [], "unordered": False,
            "environment_dependent": False,
        })

    def route(self, method: str, path: str) -> str:
        """先按写死的路径匹配，再按带参数的；方法不对时取同一路径的任意一条。"""
        found = []
        for route in self.routes:
            pattern = re.sub(r"\\\{\\\*\w+\\\}", ".*", re.escape(route["path"]))
            pattern = re.sub(r"\\\{\w+\\\}", "[^/]*", pattern)
            if re.fullmatch(pattern, path):
                found.append((route["method"] != method, route["path"].count("{"), route["id"]))
        return min(found)[2] if found else "gateway.fallback"

    def add_file(self, group: str) -> None:
        for case in yaml.safe_load((REPO / "tools/parity/cases.yaml").read_text())[group]:
            case = dict(case)
            if "json" in case:
                case["json_body"] = case.pop("json")
            self.add(case.pop("id"), case.pop("do"), **case)

    def add_per_route(self) -> None:
        """每条路由都试：不登录、方法不对、编号不合法、正文不合法。都不应当改动数据。"""
        add = functools.partial(self.add, rejected=True)
        for route in self.routes:
            method, path, name = route["method"], route["path"], route["id"]
            number = re.sub(r"\{\*?\w+\}", "1", path)
            has_body = route["request"]["body"] == "json-object"
            if route["auth"] != "public" and "download" != route["auth"]:
                add(f"no-login.{name}", f"{method} {number}", auth="none",
                    json_body={} if has_body else None)
            add(f"wrong-method.{name}", f"PATCH {number}")
            if "int" in route["request"]["path"].values():
                for label, value in (("zero", "0"), ("negative", "-1"), ("fraction", "1.5"),
                                     ("huge", "99999999999999999999"), ("space", "%201"),
                                     ("full-width", "１"), ("empty", "")):
                    add(f"id-{label}.{name}", f"{method} " + re.sub(r"\{\w+\}", value, path),
                        json_body={} if has_body else None)
            for key, parameter in route["request"]["query"].items():
                if parameter["type"] in ("int", "float") and parameter["source"] == "declared":
                    for value in ("-1", "0", "1.5", "", "99999999999999999999", " 5 "):
                        add(f"query-{key}={value or 'empty'}.{name}", f"{method} {number}",
                            query={key: value})
            if has_body:
                for label, text in (("malformed", "{"), ("array", "[]"), ("null", "null"),
                                    ("string", '"x"'), ("empty", ""), ("duplicate", '{"x":1,"x":NaN}')):
                    if name != "catalog.setup_save" or label != "duplicate":
                        add(f"body-{label}.{name}", f"{method} {number}", raw=text)
                add(f"body-text.{name}", f"{method} {number}", raw="[]", content_type="text/plain")

    def write(self, corpus: Path, assets: Path) -> Path:
        corpus.mkdir()
        shutil.copytree(assets, corpus / "assets")
        (corpus / "assets/fake.tar.gz").write_bytes(b"not gzip")
        shutil.copy(REPO / "rust/modules/subtitles/tests/fixtures/chinese.ttf", corpus / "assets/中文 字体.ttf")
        with tarfile.open(corpus / "assets/nothing.tar.gz", "w:gz") as archive:
            archive.add(corpus / "assets/corpus-upload.txt", "readme.txt")
        lines = "".join(json.dumps(case, ensure_ascii=False) + "\n" for case in self.cases)
        for name in ("normal", "boundary", "error"):
            (corpus / f"{name}.jsonl").write_text(lines if name == "normal" else "")
        return corpus
