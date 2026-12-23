"""同一个数据目录轮流交给旧版和新版使用，检查数据不丢、两边看到的一样。

    <装好后端依赖的 python> tools/parity/roundtrip.py [--no-build] [--report 目录]

两条路线都从空目录开始：旧→新→旧，新→旧→新。每一站先核对上一站留下的内容，再以用户的方式使用一遍
（播放、收藏、标签、分类、媒体库密码、管理员密码、设置、封面、改标题、加文件、改名、备份）。
最后一站恢复上一站做的完整备份。退出码：0 全部通过，1 有不一致，2 没跑完。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import sqlite3
import sys
import time
from pathlib import Path

from supplement import PICTURE
from world import FIXED_MTIME, PASSWORD, USER, World, build, check_built

LIBRARY, HOME = "media", "家庭录像"
# 两版扫描后封面不同的影片（DIFF-134）：旧版拿剧照和别的影片的图，也换掉用户选的。没有封面时显示截图。
COVERS = {"python": {"葬送的芙莉莲 S01E01.mkv": "葬送的芙莉莲 S01E01.still.jpg",
                     "葬送的芙莉莲 S01E02.mkv": "葬送的芙莉莲 S01E01.still.jpg",
                     "中文剧名 第二集.mkv": "中文剧名 第一集.jpg", "SNIS-001.mkv": "poster.jpg"},
          "rust": {"葬送的芙莉莲 S01E01.mkv": "poster.jpg", "葬送的芙莉莲 S01E02.mkv": "poster.jpg",
                   "中文剧名 第二集.mkv": ""}}
KEPT, RENAMED, GONE = "生日 100% #1.mkv", "改名-{}.mkv", "会消失.mkv"
HOUR = 3600
RENAMED_FIELDS = {"code", "clean_title", "display_title", "episode_label", "local_metadata"}
DEFAULT = (["python", "rust", "python"], ["rust", "python", "rust"])


class Checks:
    def __init__(self) -> None:
        self.passed = 0
        self.failed: list[str] = []

    def equal(self, name: str, before, after) -> None:
        if before == after:
            self.passed += 1
            return
        for line in differences(before, after):
            line = re.sub(r"/[^ \"]*?/library/", "", line)
            self.failed.append(f"{name}：{line}")
            print(f"  不一致：{name}：{line}"[:400], flush=True)


def differences(left, right, path: str = "") -> list[str]:
    if isinstance(left, dict) and isinstance(right, dict):
        return [line for key in [*left, *(key for key in right if key not in left)]
                if left.get(key, "<无>") != right.get(key, "<无>")
                for line in differences(left.get(key, "<无>"), right.get(key, "<无>"),
                                        f"{path}/{key}")]
    return [f"{path} {json.dumps(left, ensure_ascii=False)} → "
            f"{json.dumps(right, ensure_ascii=False)}"]


class User:
    """以用户的方式使用其中一边。"""

    def __init__(self, side, password: str) -> None:
        self.side, self.password = side, password

    def call(self, method: str, path: str, body=None, **options):
        status, answer = self.side.call(method, path, body, auth=(USER, self.password), **options)
        if status != 200:
            raise RuntimeError(f"{self.side.name} {method} {path} → {status} {answer[:300]!r}")
        return answer

    def json(self, method: str, path: str, body=None, **options):
        return json.loads(self.call(method, path, body, **options))

    def movies(self) -> dict[str, dict]:
        return {movie["path"]: movie for movie in
                self.json("GET", "/api/movies?limit=1000")["movies"]}

    def id(self, name: str) -> int:
        return next(movie["id"] for path, movie in self.movies().items() if path.endswith(name))

    def scan(self, root: Path | None = None) -> None:
        self.call("GET", "/api/scan", query={"media_root": str(root)} if root else None)
        self.wait()

    def wait(self, libraries: int = 0) -> None:
        """等扫描和刮削都停下来。`libraries` 是至少应该扫过的媒体库数。"""
        deadline, quiet = time.monotonic() + 180, 0
        while quiet < 12:
            if time.monotonic() > deadline:
                raise RuntimeError(f"{self.side.name} 扫描没有结束")
            time.sleep(0.25)
            roots = self.json("GET", "/api/scan/status")["roots"].values()
            busy = len(roots) < libraries or any(
                root["status"] in ("scanning", "scanned", "scraping") for root in roots)
            quiet = 0 if busy else quiet + 1


def seen_by(user: User, libraries: dict[str, str]) -> dict[str, object]:
    """用户在界面上能看到的内容，按影片路径排列。"""
    movies = user.movies()
    details = {path: user.json("GET", f"/api/detail/{movie['id']}")
               for path, movie in movies.items()}
    for detail in details.values():
        del detail["updated_at"]  # 每次扫描都会更新
    paths = {movie["id"]: path for path, movie in movies.items()}
    settings = user.json("GET", "/api/library-settings")
    roots = [one["media_root"] for one in settings]

    def listed(path: str) -> list[str]:
        return sorted(movie["path"] for movie in user.json("GET", path)["movies"])

    def image(movie_id: int) -> str:
        status, body = user.side.call("GET", f"/api/cover/{movie_id}", auth=(USER, user.password))
        return hashlib.sha256(body).hexdigest()[:12] if status == 200 else str(status)

    return {
        "影片": {path: movie["id"] for path, movie in movies.items()},
        "播放进度": {path: user.json("GET", f"/api/progress/{movie['id']}")
                 for path, movie in movies.items()},
        "继续观看": listed("/api/recent-watched?limit=1000"),
        "收藏": listed("/api/favorites?limit=1000"),
        "标签": {path: sorted(detail.get("tags") or []) for path, detail in details.items()},
        "分类": {one["name"]: sorted(paths.get(movie, "已不存在") for movie in one["movie_ids"])
               for one in user.json("GET", "/api/categories")},
        "媒体库": {one["media_root"]: {key: one[key] for key in ("scraper", "enabled")}
                for one in settings},
        "媒体库密码": {root: [user.json("POST", "/api/library-verify",
                                   {"media_root": root, "password": word})
                         for word in (password, "wrong")]
                  for root, password in libraries.items()},
        "设置": user.json("GET", "/api/config"),
        "目录": {root: folders(user.json("GET", "/api/folders", query={"media_root": root})["tree"])
               for root in roots},
        "特典显示": user.json("GET", "/api/folder/specials", query={
            "folder": "Anime/葬送的芙莉莲", "media_root": next(iter(libraries))})["show_specials"],
        "资料": details,
        "封面": {path: image(movie["id"]) for path, movie in movies.items()},
    }


def folders(tree: list[dict]) -> dict[str, dict]:
    """文件夹和里面的影片数。显示名两版不同（DIFF-106），封面另外比较。"""
    return {one["path"]: {"影片": one["movie_count"], "视频": one["video_count"],
                          "已看": one["watched_count"], "下级": folders(one["children"])}
            for one in tree}


def after_scan(before: dict[str, dict], after: dict[str, dict]) -> dict[str, dict]:
    """换一版重新扫描后，资料里允许的变化：补上原来空着的，和按文件名重新识别的（DIFF-031、045、116）。
    原来有内容的不能变空，其余的不能变。"""
    result = {}
    for path, old in before.items():
        new = after.get(path, {})
        named = RENAMED_FIELDS | ({"title"} if not old["scraper_source"] and new.get("scraper_source")
                                  else set())
        result[path] = {key: new.get(key) if value and not (key in named and new.get(key)) else value
                        for key, value in old.items()}
    return result


class Route:
    """一条路线：几站轮流使用同一个数据目录。"""

    def __init__(self, world: World, checks: Checks, stops: list[str]) -> None:
        self.world, self.checks, self.stops = world, checks, stops
        self.root = world.root / "-".join(stops)
        self.data = self.root / "data"
        self.media = self.root / "library"
        shutil.copytree(world.fixtures / "media", self.media / LIBRARY,  # 新版不扫描这两种目录（DIFF-047）
                        ignore=shutil.ignore_patterns(".hidden", "__MACOSX"))
        (self.media / HOME).mkdir()
        for index, name in enumerate((KEPT, RENAMED.format("开始"), GONE)):
            self.add(name, index)
        self.password = PASSWORD
        self.libraries: dict[str, str] = {}
        self.before: dict[str, object] = {}
        self.schema: list = []

    def add(self, name: str, hours: int) -> None:
        """每个文件的修改时间都不同，和真实文件一样。"""
        target = self.media / HOME / name
        shutil.copy(self.world.fixtures / "media/JAV/SNIS-001/SNIS-001.mkv", target)
        moment = FIXED_MTIME + (hours + 1) * HOUR
        os.utime(target, (moment, moment))

    def run(self) -> None:
        for number, name in enumerate(self.stops):
            title = "→".join(self.stops[:number + 1])
            print(f"== {title}", flush=True)
            start = self.world.python if name == "python" else self.world.rust
            side = start(self.data, MEDIA_ROOT=str(self.media))
            user = User(side, self.password)
            if number == 0:
                self.first_run(user)
            else:
                self.arrive(user, title)
            self.use(user, number, title)
            if number == len(self.stops) - 1:
                self.restore(user, title)
            else:
                self.before = seen_by(user, self.libraries)
                self.backed_up = (self.password, dict(self.libraries))
                # 旧版的完整备份会漏掉 WAL 里的数据（DIFF-002），所以用它的核心备份。
                kind, name = ("core", "a.db") if side.name == "python" else ("full", "a.tar.gz")
                self.backup = name, user.call("GET", f"/api/backup?backup_type={kind}")
                self.token = user.json("POST", "/api/auth/login",
                                       {"username": USER, "password": self.password})["token"]
            side.stop()
            self.check_files(side, title)

    def first_run(self, user: User) -> None:
        user.side.call("POST", "/api/auth/setup", {"username": USER, "password": self.password})
        roots = {name: str(self.media / name) for name in (LIBRARY, HOME)}
        user.call("POST", "/api/setup/save", {"libraries": [
            {"media_root": roots[LIBRARY], "scraper": "auto", "password": "库密码-1"},
            {"media_root": roots[HOME], "scraper": "none"}]})
        user.wait(len(roots))
        user.scan()  # 第二次扫描才会把本地封面写回来，两版都如此
        self.libraries = {roots[LIBRARY]: "库密码-1"}

    def arrive(self, user: User, title: str) -> None:
        after = seen_by(user, self.libraries)
        for name, before in self.before.items():
            self.checks.equal(f"[{title}] {name}", before, after[name])
        status, _ = user.side.call("GET", "/api/movies", headers={
            "Authorization": f"Bearer {self.token}"})
        self.checks.equal(f"[{title}] 上一站的登录仍有效", 200, status)
        user.scan()
        rescanned = seen_by(user, self.libraries)
        for path, detail in rescanned["资料"].items():
            if Path(path).name in COVERS[user.side.name]:
                self.checks.equal(f"[{title}] {Path(path).name} 扫描后的封面",
                                  (COVERS[user.side.name][Path(path).name], True),
                                  (Path(detail["cover_local"] or "").name, len(rescanned["封面"][path]) > 3))
                detail["cover_local"] = after["资料"][path]["cover_local"]
                rescanned["封面"][path] = after["封面"][path]
        rescanned["资料"] = after_scan(after["资料"], rescanned["资料"])
        for name, before in after.items():
            self.checks.equal(f"[{title}] 重新扫描后的{name}", before, rescanned[name])

    def covers(self, user: User, title: str, movie: int) -> None:
        """用户选的封面，上传的和用网址的，新版扫描后还在（DIFF-134）。旧版会换掉。"""
        chosen = (self.world.fixtures / "http-corpus/assets/cover.jpg").read_bytes()
        poster = user.id("SNIS-001.mkv")  # 文件夹里有 poster.jpg
        user.call("POST", f"/api/movies/{poster}/cover", upload=("cover.jpg", chosen))
        user.call("POST", f"/api/movies/{movie}/cover", {"url": PICTURE})
        before = [user.call("GET", f"/api/cover/{one}") for one in (poster, movie)]
        user.scan()
        after = [user.call("GET", f"/api/cover/{one}") for one in (poster, movie)]
        self.checks.equal(f"[{title}] 用户选的封面扫描后还在", True, before == after)

    def use(self, user: User, number: int, title: str) -> None:
        check = self.checks.equal
        library, home = str(self.media / LIBRARY), self.media / HOME
        kept, renamed = user.id(KEPT), user.id(self.renamed(number))
        position = 100 * (number + 1)
        for movie in (kept, renamed):
            user.call("POST", f"/api/progress/{movie}", {"position": position, "duration": 8000})
            user.call("POST", f"/api/movies/{movie}/tags", {"tag": f"第{number}站"})
        user.call("POST", f"/api/movies/{renamed}/tags", {"tag": "favorite"})
        user.call("POST", f"/api/progress/{user.id('SNIS-001.mkv')}",
                  {"position": 7900, "duration": 8000, "stopped": True})
        user.call("POST", "/api/folder/watched", {
            "folder": "Edge Cases/同目录双集", "media_root": library, "watched": number % 2 == 0})
        user.call("POST", "/api/folder/specials", {
            "folder": "Anime/葬送的芙莉莲", "media_root": library, "show_specials": number % 2 == 0})
        user.call("POST", "/api/categories", {"name": f"分类 {number}", "movie_ids": [kept, renamed]})
        user.call("PUT", f"/api/movies/{kept}", {"title": f"生日'{number}'\"%_"})
        user.call("POST", "/api/config", {"scraper_http_timeout": 11 + number})
        self.libraries[library] = f"库密码-{number}"
        user.call("POST", "/api/library-passwords",
                  {"media_root": library, "password": self.libraries[library]})
        picture = "http-corpus/assets/cover.jpg" if number % 2 else "media/JAV/SNIS-001/poster.jpg"
        user.call("POST", f"/api/movies/{kept}/cover",
                  upload=("cover.jpg", (self.world.fixtures / picture).read_bytes()))
        if user.side.name == "rust":
            self.covers(user, title, renamed)
        password = f"新密码-{number}-Pass"
        user.call("POST", "/api/auth/change-password", {
            "old_username": USER, "old_password": self.password,
            "new_username": USER, "new_password": password})
        self.password = user.password = password

        # 新增一个文件，改名一个文件。新版沿用原来的记录（DIFF-111），旧版当成新影片。
        self.add(f"新增 {number}.mkv", 10 + number)
        before = user.json("GET", f"/api/detail/{renamed}")
        os.rename(home / self.renamed(number), home / self.renamed(number + 1))
        user.scan(home)
        now = user.id(self.renamed(number + 1))
        progress = user.json("GET", f"/api/progress/{now}")["position"]
        if user.side.name == "rust":
            check(f"[{title}] 改名后沿用记录", (renamed, position, before["tags"]),
                  (now, progress, user.json("GET", f"/api/detail/{now}")["tags"]))
        check(f"[{title}] 新增的文件", True, f"新增 {number}.mkv" in
              "".join(user.movies()))
        self.come_and_go(user, number, title)

    def renamed(self, number: int) -> str:
        return RENAMED.format(number if number else "开始")

    def come_and_go(self, user: User, number: int, title: str) -> None:
        """一个文件在前两站之间消失又回来，期间它的记录不能弄乱别的记录。"""
        home = self.media / HOME
        if number == 0:
            user.call("POST", f"/api/progress/{user.id(GONE)}", {"position": 500, "duration": 8000})
            os.rename(home / GONE, self.root / GONE)
            user.scan(home)
            self.checks.equal(f"[{title}] 消失的文件", False, GONE in "".join(user.movies()))
        elif number == 1:
            os.rename(self.root / GONE, home / GONE)
            user.scan(home)
            user.call("POST", f"/api/progress/{user.id(GONE)}", {"position": 700, "duration": 8000})

    def restore(self, user: User, title: str) -> None:
        """恢复上一站的备份，用户自己的数据应当回到上一站结束时。"""
        with sqlite3.connect(self.data / "browser.db", timeout=10) as database:
            database.execute("PRAGMA wal_checkpoint(TRUNCATE)")  # 旧版恢复时不清理 WAL（F-06）
        database.close()
        status, answer = user.side.call("POST", "/api/restore/upload", auth=(USER, user.password),
                                        upload=self.backup)
        self.checks.equal(f"[{title}] 恢复上一站的备份", (200, ""),
                          (status, answer.decode() if status != 200 else ""))
        user.wait()
        after = seen_by(user, self.backed_up[1])
        for name in ("播放进度", "收藏", "标签", "分类", "媒体库", "媒体库密码", "封面"):
            before = self.before[name]
            if name == "封面":  # 文件已经改名的，截图自然取不到
                before = {path: cover for path, cover in before.items() if Path(path).exists()}
                after[name] = {path: after[name].get(path) for path in before}
            self.checks.equal(f"[{title}] 恢复上一站的备份后的{name}", before, after[name])

    def check_files(self, side, title: str) -> None:
        with sqlite3.connect(self.data / "browser.db") as database:
            self.checks.equal(f"[{title}] 数据库完好", [("ok",)],
                              database.execute("PRAGMA integrity_check").fetchall())
            self.checks.equal(f"[{title}] 外键", [],
                              database.execute("PRAGMA foreign_key_check").fetchall())
            schema = database.execute("SELECT type, name, sql FROM sqlite_master ORDER BY 1, 2").fetchall()
        database.close()
        if self.schema:
            self.checks.equal(f"[{title}] 表结构", self.schema, schema)
        self.schema = schema
        errors = [line for line in side.log.read_text().splitlines()
                  if "Traceback" in line or "panicked" in line]
        self.checks.equal(f"[{title}] 日志里的异常", [], errors)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--no-build", action="store_true", help="使用上次构建的程序")
    parser.add_argument("--route", action="append", type=lambda text: text.split(","),
                        help="自定路线，例如 python,python；可以写多次")
    parser.add_argument("--report", type=Path, help="把两边的日志和数据库存到这里")
    arguments = parser.parse_args()
    if arguments.no_build:
        check_built()
    else:
        build()
    checks = Checks()
    with World() as world:
        try:
            for stops in arguments.route or DEFAULT:
                Route(world, checks, stops).run()
        finally:
            if arguments.report:
                arguments.report.mkdir(parents=True, exist_ok=True)
                for side in world.sides:
                    shutil.copy(side.log, arguments.report / side.log.name)
    print(f"通过 {checks.passed} 项，不一致 {len(checks.failed)} 处")
    return 1 if checks.failed else 0


if __name__ == "__main__":
    sys.exit(main())
